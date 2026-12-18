//! Serverless peer host and guest join transport modeling `iroh` `EndpointTicket`
//! dialing, `iroh-gossip` topic admission control, world lock enforcement, and
//! `LoroDoc`-compatible world state synchronization.

use crate::acl::current_unix_secs;
use crate::crdt::{CheckpointMeta, CheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS};
use crate::crypto::{hex_decode, hex_encode, Keypair, PublicKey};
use crate::json::{self, obj, JsonValue};
use crate::signed_invite::{
    parse_join_input, EndpointTicket, InviteError, InvitePayload, JoinInput,
    INVITE_PROTOCOL_VERSION,
};
use crate::world::{ManifoldKind, TopicId, WorldConfig, WorldDoc};
use std::collections::HashSet;
use std::fmt;
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinError {
    InvalidInvite(InviteError),
    ConnectionFailed(String),
    ProtocolMismatch(String),
    WorldLocked,
    TopicRotated,
    HostKeyMismatch,
}

impl fmt::Display for JoinError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JoinError::InvalidInvite(e) => write!(f, "{e}"),
            JoinError::ConnectionFailed(msg) => {
                write!(
                    f,
                    "Could not connect to the host's world ({msg}). The host may be offline."
                )
            }
            JoinError::ProtocolMismatch(msg) => {
                write!(f, "Protocol mismatch with host: {msg}.")
            }
            JoinError::WorldLocked => {
                write!(
                    f,
                    "This world is currently locked by the host. Ask the host to unlock it."
                )
            }
            JoinError::TopicRotated => {
                write!(f, "This invite link has been revoked because the host rotated the world Topic ID. Ask the host for a new invite link.")
            }
            JoinError::HostKeyMismatch => {
                write!(
                    f,
                    "Host identity verification failed (endpoint public key mismatch)."
                )
            }
        }
    }
}

impl std::error::Error for JoinError {}

impl From<InviteError> for JoinError {
    fn from(e: InviteError) -> Self {
        JoinError::InvalidInvite(e)
    }
}

#[derive(Debug, Clone)]
struct HostSharedState {
    doc: WorldDoc,
    connected_guests: Vec<String>,
    checkpoints: CheckpointStore,
    /// Signatures of explicitly host-approved invites allowed even while the world is locked.
    approved_invite_sigs: HashSet<String>,
}

/// Live serverless world host bound to a local socket (modeling an `iroh` endpoint).
pub struct WorldHost {
    keypair: Keypair,
    listen_addr: SocketAddr,
    shared: Arc<Mutex<HostSharedState>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl WorldHost {
    pub fn start(keypair: Keypair, config: WorldConfig, bind_addr: &str) -> std::io::Result<Self> {
        Self::start_inner(keypair, config, bind_addr, CheckpointStore::default())
    }

    /// Starts a live serverless world host with a disk-backed [`CheckpointStore`]
    /// persisted under `state_dir/checkpoints/`.
    pub fn start_with_state_dir(
        keypair: Keypair,
        config: WorldConfig,
        bind_addr: &str,
        state_dir: &Path,
    ) -> std::io::Result<Self> {
        let checkpoints = CheckpointStore::open(state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Self::start_inner(keypair, config, bind_addr, checkpoints)
    }

    fn start_inner(
        keypair: Keypair,
        config: WorldConfig,
        bind_addr: &str,
        checkpoints: CheckpointStore,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let listen_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let shared = Arc::new(Mutex::new(HostSharedState {
            doc: WorldDoc::new(config),
            connected_guests: Vec::new(),
            checkpoints,
            approved_invite_sigs: HashSet::new(),
        }));
        let shared_clone = Arc::clone(&shared);
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);
        let host_pubkey = keypair.public;

        let handle = thread::spawn(move || {
            while !shutdown_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, peer_addr)) => {
                        serve_guest_stream(stream, peer_addr, host_pubkey, &shared_clone);
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok(Self {
            keypair,
            listen_addr,
            shared,
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn ticket(&self) -> EndpointTicket {
        EndpointTicket {
            node_id: self.keypair.public,
            addrs: vec![self.listen_addr.to_string()],
            relay_url: None,
        }
    }

    pub fn current_config(&self) -> WorldConfig {
        self.shared.lock().unwrap().doc.config.clone()
    }

    pub fn current_doc(&self) -> WorldDoc {
        self.shared.lock().unwrap().doc.clone()
    }

    pub fn connected_guests(&self) -> Vec<String> {
        self.shared.lock().unwrap().connected_guests.clone()
    }

    pub fn create_invite(&self, ttl_secs: Option<u64>) -> InvitePayload {
        let cfg = self.current_config();
        let ticket = self.ticket();
        InvitePayload::create_signed(&cfg, &ticket, &self.keypair, ttl_secs)
    }

    /// Creates a scoped signed invite and registers its signature as explicitly
    /// host-approved so the recipient can enter even if the world is locked.
    /// Cleared automatically whenever `rotate_topic()` is called.
    pub fn create_approved_invite(&self, ttl_secs: Option<u64>) -> InvitePayload {
        let invite = self.create_invite(ttl_secs);
        let sig_hex = hex_encode(&invite.signature);
        self.shared
            .lock()
            .unwrap()
            .approved_invite_sigs
            .insert(sig_hex);
        invite
    }

    pub fn rotate_topic(&self) -> TopicId {
        let mut guard = self.shared.lock().unwrap();
        guard.doc.revision += 1;
        guard.approved_invite_sigs.clear();
        guard.doc.config.rotate_topic()
    }

    pub fn set_locked(&self, locked: bool) {
        let mut guard = self.shared.lock().unwrap();
        guard.doc.config.set_locked(locked);
    }

    /// Mutates a scene object on the active hosted world and bumps its monotonic revision.
    pub fn upsert_scene_object(&self, key: impl Into<String>, value: impl Into<String>) {
        let mut guard = self.shared.lock().unwrap();
        guard.doc.scene_objects.insert(key.into(), value.into());
        guard.doc.revision += 1;
    }

    /// Saves a manual or automatic checkpoint of the active hosted world.
    pub fn save_checkpoint(
        &self,
        name: Option<&str>,
        automatic: bool,
    ) -> Result<CheckpointMeta, String> {
        let mut guard = self.shared.lock().unwrap();
        let now = current_unix_secs();
        let acl_epoch = guard.doc.revision;
        let bytes = guard.doc.to_json().to_json_string().into_bytes();
        match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(explicit) => guard
                .checkpoints
                .save_persisted(explicit, acl_epoch, now, bytes, automatic)
                .map_err(|e| e.to_string()),
            None if automatic => guard
                .checkpoints
                .save_automatic(acl_epoch, now, bytes)
                .map_err(|e| e.to_string()),
            None => {
                let default_name = format!("checkpoint-{now}");
                guard
                    .checkpoints
                    .save_persisted(default_name, acl_epoch, now, bytes, false)
                    .map_err(|e| e.to_string())
            }
        }
    }

    /// Lists all checkpoints stored for the active hosted world.
    pub fn list_checkpoints(&self) -> Vec<CheckpointMeta> {
        self.shared.lock().unwrap().checkpoints.list()
    }

    /// Restores the active hosted world from a named checkpoint while preserving
    /// current access controls (`locked`, `topic_id`, `owner_pubkey`) and monotonically
    /// advancing `revision`.
    pub fn restore_checkpoint(&self, name: &str) -> Result<(CheckpointMeta, WorldDoc), String> {
        let mut guard = self.shared.lock().unwrap();
        let meta = guard
            .checkpoints
            .get_meta(name)
            .cloned()
            .ok_or_else(|| format!("checkpoint '{name}' not found"))?;
        let bytes = guard
            .checkpoints
            .get(name)
            .ok_or_else(|| format!("checkpoint '{name}' not found"))?
            .to_vec();
        let text = String::from_utf8(bytes)
            .map_err(|e| format!("invalid checkpoint UTF-8 payload: {e}"))?;
        let parsed = json::parse(&text).map_err(|e| format!("invalid checkpoint JSON: {e}"))?;
        let mut restored = parse_synced_world_doc(Some(&parsed)).map_err(|e| e.to_string())?;

        // Preserve current host access controls and monotonic revision across rollback.
        restored.config.locked = guard.doc.config.locked;
        restored.config.topic_id = guard.doc.config.topic_id;
        restored.config.owner_pubkey = guard.doc.config.owner_pubkey;
        restored.revision = guard.doc.revision.max(restored.revision) + 1;

        guard.doc = restored.clone();
        Ok((meta, restored))
    }
}

impl Drop for WorldHost {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn serve_guest_stream(
    mut stream: TcpStream,
    peer_addr: SocketAddr,
    host_pubkey: PublicKey,
    shared: &Arc<Mutex<HostSharedState>>,
) {
    // On macOS/BSD and Windows, accept() inherits non-blocking mode from the listener.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    handle_guest_handshake(&mut stream, peer_addr, host_pubkey, shared);
}

fn handle_guest_handshake(
    stream: &mut TcpStream,
    peer_addr: SocketAddr,
    host_pubkey: PublicKey,
    shared: &Arc<Mutex<HostSharedState>>,
) {
    let cloned = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }

    let req = match json::parse(line.trim()) {
        Ok(v) => v,
        Err(_) => {
            let _ = send_json_line(
                stream,
                &obj(vec![
                    ("status", JsonValue::String("error".into())),
                    ("code", JsonValue::String("malformed".into())),
                ]),
            );
            return;
        }
    };

    let version = req.get("version").and_then(JsonValue::as_u64).unwrap_or(0) as u32;
    if version != INVITE_PROTOCOL_VERSION {
        let _ = send_json_line(
            stream,
            &obj(vec![
                ("status", JsonValue::String("error".into())),
                ("code", JsonValue::String("version_mismatch".into())),
            ]),
        );
        return;
    }

    let req_topic = req.get("topic_id").and_then(JsonValue::as_str);
    let req_invite_sig = req.get("invite_sig").and_then(JsonValue::as_str);
    let guest_name = req
        .get("guest_name")
        .and_then(JsonValue::as_str)
        .unwrap_or("Explorer")
        .to_string();

    let mut guard = shared.lock().unwrap();
    // If a signed invite specified a TopicId, enforce exact match (reject rotated topics).
    if let Some(topic_hex) = req_topic {
        if topic_hex != guard.doc.config.topic_hex() {
            let _ = send_json_line(
                stream,
                &obj(vec![
                    ("status", JsonValue::String("error".into())),
                    ("code", JsonValue::String("topic_rotated".into())),
                ]),
            );
            return;
        }
    }

    if guard.doc.config.locked {
        let approved = req_invite_sig
            .map(|sig| guard.approved_invite_sigs.contains(sig))
            .unwrap_or(false);
        if !approved {
            let _ = send_json_line(
                stream,
                &obj(vec![
                    ("status", JsonValue::String("error".into())),
                    ("code", JsonValue::String("world_locked".into())),
                ]),
            );
            return;
        }
    }

    let guest_label = format!("{guest_name} ({peer_addr})");
    if !guard.connected_guests.contains(&guest_label) {
        guard.connected_guests.push(guest_label);
    }

    let resp = obj(vec![
        ("status", JsonValue::String("ok".into())),
        ("host_pubkey", JsonValue::String(hex_encode(&host_pubkey))),
        ("doc", guard.doc.to_json()),
    ]);
    let _ = send_json_line(stream, &resp);
}

fn send_json_line(stream: &mut TcpStream, val: &JsonValue) -> std::io::Result<()> {
    writeln!(stream, "{}", val.to_json_string())?;
    stream.flush()
}

/// Validates an invite link or raw ticket and dials the host to sync `WorldDoc`.
pub fn join_world_from_input(raw_input: &str, guest_name: &str) -> Result<WorldDoc, JoinError> {
    let parsed = parse_join_input(raw_input)?;
    match parsed {
        JoinInput::Invite(invite) => {
            let ticket = invite.decoded_ticket()?;
            let sig_hex = hex_encode(&invite.signature);
            dial_host_with_invite_sig(&ticket, Some(&invite.topic_id), Some(&sig_hex), guest_name)
        }
        JoinInput::RawTicket(ticket) => dial_host(&ticket, None, guest_name),
    }
}

pub fn dial_host(
    ticket: &EndpointTicket,
    expected_topic: Option<&TopicId>,
    guest_name: &str,
) -> Result<WorldDoc, JoinError> {
    dial_host_with_invite_sig(ticket, expected_topic, None, guest_name)
}

fn dial_host_with_invite_sig(
    ticket: &EndpointTicket,
    expected_topic: Option<&TopicId>,
    invite_sig: Option<&str>,
    guest_name: &str,
) -> Result<WorldDoc, JoinError> {
    let mut last_err = String::from("no addresses in ticket");
    let mut stream_opt = None;
    for addr in &ticket.addrs {
        match addr.parse::<SocketAddr>() {
            Ok(sock_addr) => match TcpStream::connect_timeout(&sock_addr, Duration::from_secs(2)) {
                Ok(s) => {
                    stream_opt = Some(s);
                    break;
                }
                Err(e) => last_err = format!("{addr}: {e}"),
            },
            Err(e) => last_err = format!("invalid address '{addr}': {e}"),
        }
    }

    let mut stream = stream_opt.ok_or(JoinError::ConnectionFailed(last_err))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));

    let mut req_fields = vec![
        ("version", JsonValue::Number(INVITE_PROTOCOL_VERSION as f64)),
        ("guest_name", JsonValue::String(guest_name.to_string())),
    ];
    if let Some(topic) = expected_topic {
        req_fields.push(("topic_id", JsonValue::String(hex_encode(topic))));
    }
    if let Some(sig) = invite_sig {
        req_fields.push(("invite_sig", JsonValue::String(sig.to_string())));
    }
    send_json_line(&mut stream, &obj(req_fields))
        .map_err(|e| JoinError::ConnectionFailed(e.to_string()))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| JoinError::ConnectionFailed(e.to_string()))?;
    let resp = json::parse(line.trim())
        .map_err(|e| JoinError::ProtocolMismatch(format!("invalid response JSON: {e}")))?;

    match resp.get("status").and_then(JsonValue::as_str) {
        Some("ok") => {
            let host_pk_hex = resp
                .get("host_pubkey")
                .and_then(JsonValue::as_str)
                .ok_or_else(|| JoinError::ProtocolMismatch("missing host_pubkey".into()))?;
            let host_pk_bytes = hex_decode(host_pk_hex)
                .map_err(|_| JoinError::ProtocolMismatch("invalid host_pubkey hex".into()))?;
            if host_pk_bytes.as_slice() != ticket.node_id.as_slice() {
                return Err(JoinError::HostKeyMismatch);
            }
            parse_synced_world_doc(resp.get("doc"))
        }
        Some("error") => match resp.get("code").and_then(JsonValue::as_str) {
            Some("world_locked") => Err(JoinError::WorldLocked),
            Some("topic_rotated") => Err(JoinError::TopicRotated),
            Some("version_mismatch") => Err(JoinError::ProtocolMismatch(
                "incompatible protocol version".into(),
            )),
            other => Err(JoinError::ProtocolMismatch(format!(
                "host rejected join ({})",
                other.unwrap_or("unknown")
            ))),
        },
        _ => Err(JoinError::ProtocolMismatch(
            "unexpected handshake response".into(),
        )),
    }
}

fn parse_synced_world_doc(doc_val: Option<&JsonValue>) -> Result<WorldDoc, JoinError> {
    let doc = doc_val.ok_or_else(|| JoinError::ProtocolMismatch("missing world doc".into()))?;
    let w = doc
        .get("world")
        .ok_or_else(|| JoinError::ProtocolMismatch("missing world config".into()))?;

    let world_name = w
        .get("world_name")
        .and_then(JsonValue::as_str)
        .ok_or_else(|| JoinError::ProtocolMismatch("missing world_name".into()))?
        .to_string();
    let manifold = w
        .get("manifold")
        .and_then(JsonValue::as_str)
        .and_then(ManifoldKind::from_str_loose)
        .ok_or_else(|| JoinError::ProtocolMismatch("invalid manifold".into()))?;
    let radius = w
        .get("radius")
        .and_then(JsonValue::as_f64)
        .ok_or_else(|| JoinError::ProtocolMismatch("missing radius".into()))?;
    let world_seed = w
        .get("world_seed")
        .and_then(JsonValue::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| JoinError::ProtocolMismatch("missing world_seed".into()))?;
    let gen_version = w
        .get("gen_version")
        .and_then(JsonValue::as_u64)
        .unwrap_or(1) as u32;
    let topic_id: TopicId = w
        .get("topic_id")
        .and_then(JsonValue::as_str)
        .and_then(|h| hex_decode(h).ok())
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| JoinError::ProtocolMismatch("invalid topic_id".into()))?;
    let owner_pubkey: PublicKey = w
        .get("owner_pubkey")
        .and_then(JsonValue::as_str)
        .and_then(|h| hex_decode(h).ok())
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| JoinError::ProtocolMismatch("invalid owner_pubkey".into()))?;
    let locked = w
        .get("locked")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let revision = doc.get("revision").and_then(JsonValue::as_u64).unwrap_or(1);

    let mut scene_objects = std::collections::BTreeMap::new();
    if let Some(scene) = doc.get("scene").and_then(JsonValue::as_obj) {
        for (k, v) in scene {
            if let Some(s) = v.as_str() {
                scene_objects.insert(k.clone(), s.to_string());
            }
        }
    }

    Ok(WorldDoc {
        config: WorldConfig {
            world_name,
            manifold,
            radius,
            world_seed,
            gen_version,
            topic_id,
            owner_pubkey,
            locked,
        },
        scene_objects,
        revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_and_guest_join_sync_and_access_controls() {
        let kp = Keypair::generate();
        let cfg =
            WorldConfig::new_random("Emerald Ring", ManifoldKind::Ring, 120.0, kp.public).unwrap();
        let host = WorldHost::start(kp, cfg.clone(), "127.0.0.1:0").unwrap();

        let invite = host.create_invite(Some(3600));
        let custom_uri = invite.to_custom_uri();
        let raw_ticket = host.ticket().encode();

        // 1. Guest joins via linkpoint://join#... custom URI
        let synced = join_world_from_input(&custom_uri, "Alice").unwrap();
        assert_eq!(synced.config.world_name, "Emerald Ring");
        assert_eq!(synced.config.manifold, ManifoldKind::Ring);
        assert_eq!(synced.config.radius, 120.0);
        assert_eq!(synced.config.world_seed, cfg.world_seed);
        assert_eq!(synced.config.topic_id, cfg.topic_id);

        // 2. Guest joins via backward-compatible raw EndpointTicket
        let synced_raw = join_world_from_input(&raw_ticket, "Bob").unwrap();
        assert_eq!(synced_raw.config.world_seed, cfg.world_seed);

        // 3. Locking world rejects joins with WorldLocked
        host.set_locked(true);
        assert_eq!(
            join_world_from_input(&custom_uri, "Charlie").unwrap_err(),
            JoinError::WorldLocked
        );
        host.set_locked(false);

        // 4. Rotating TopicId invalidates previously shared invite links
        host.rotate_topic();
        assert_eq!(
            join_world_from_input(&custom_uri, "Dave").unwrap_err(),
            JoinError::TopicRotated
        );

        // 5. Fresh invite link after rotation succeeds
        let fresh_uri = host.create_invite(Some(3600)).to_custom_uri();
        let synced_fresh = join_world_from_input(&fresh_uri, "Dave").unwrap();
        assert_ne!(synced_fresh.config.topic_id, cfg.topic_id);
    }

    #[test]
    fn accepted_nonblocking_guest_stream_waits_for_delayed_handshake() {
        let kp = Keypair::generate();
        let cfg =
            WorldConfig::new_random("Delay Test", ManifoldKind::Sphere, 64.0, kp.public).unwrap();
        let topic_hex = hex_encode(&cfg.topic_id);
        let shared = Arc::new(Mutex::new(HostSharedState {
            doc: WorldDoc::new(cfg),
            connected_guests: Vec::new(),
            checkpoints: CheckpointStore::default(),
            approved_invite_sigs: HashSet::new(),
        }));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let host_pubkey = kp.public;

        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            thread::sleep(Duration::from_millis(40));
            let req = obj(vec![
                ("version", JsonValue::Number(INVITE_PROTOCOL_VERSION as f64)),
                ("guest_name", JsonValue::String("DelayedGuest".into())),
                ("topic_id", JsonValue::String(topic_hex)),
            ]);
            send_json_line(&mut stream, &req).unwrap();
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            line
        });

        let (server_stream, peer_addr) = listener.accept().unwrap();
        // Simulate macOS/BSD and Windows inheriting non-blocking mode from the listener.
        server_stream.set_nonblocking(true).unwrap();
        serve_guest_stream(server_stream, peer_addr, host_pubkey, &shared);

        let resp_line = client.join().unwrap();
        let resp = json::parse(resp_line.trim()).expect("host should return valid JSON response");
        assert_eq!(resp.get("status").and_then(JsonValue::as_str), Some("ok"));
    }
}
