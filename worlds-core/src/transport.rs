//! Serverless peer host and guest join transport modeling `iroh` `EndpointTicket`
//! dialing, `iroh-gossip` topic admission control, world lock enforcement, and
//! `LoroDoc`-compatible world state synchronization.

use crate::acl::current_unix_secs;
use crate::crdt::{CheckpointMeta, CheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS};
use crate::signed_invite::{
    parse_join_input, EndpointTicket, InviteError, InvitePayload, JoinInput,
    INVITE_PROTOCOL_VERSION,
};
use crate::world::{
    InstancePrivacy, ManifoldKind, TopicId, WorldConfig, WorldDoc, DEFAULT_MAX_PEERS,
    MAX_MAX_PEERS, MIN_MAX_PEERS,
};
use ed25519_dalek::SigningKey;
use serde_json::{json, Map, Value};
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

/// Live serverless world host bound to a local socket (modeling an `iroh` endpoint)
/// or backed by an external `iroh` `HostSession` ticket.
pub struct WorldHost {
    signing_key: SigningKey,
    listen_addr: SocketAddr,
    external_ticket: Option<String>,
    shared: Arc<Mutex<HostSharedState>>,
    checkpoint_io: Arc<Mutex<()>>,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl WorldHost {
    /// Creates a `WorldHost` state handle backed by an external `iroh` ticket
    /// (e.g. from `worlds_core::net::HostSession`) without binding a loopback TCP socket.
    pub fn from_iroh_ticket(
        signing_key: SigningKey,
        config: WorldConfig,
        iroh_ticket: String,
    ) -> Self {
        let shared = Arc::new(Mutex::new(HostSharedState {
            doc: WorldDoc::new(config),
            connected_guests: Vec::new(),
            checkpoints: CheckpointStore::default(),
            approved_invite_sigs: HashSet::new(),
        }));
        Self {
            signing_key,
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            external_ticket: Some(iroh_ticket),
            shared,
            checkpoint_io: Arc::new(Mutex::new(())),
            shutdown: Arc::new(AtomicBool::new(false)),
            handle: None,
        }
    }

    /// Creates a `WorldHost` state handle backed by an external `iroh` ticket
    /// with a disk-backed [`CheckpointStore`] persisted under `state_dir/checkpoints/`.
    pub fn from_iroh_ticket_with_state_dir(
        signing_key: SigningKey,
        config: WorldConfig,
        iroh_ticket: String,
        state_dir: &Path,
    ) -> std::io::Result<Self> {
        let checkpoints = CheckpointStore::open(state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let shared = Arc::new(Mutex::new(HostSharedState {
            doc: WorldDoc::new(config),
            connected_guests: Vec::new(),
            checkpoints,
            approved_invite_sigs: HashSet::new(),
        }));
        Ok(Self {
            signing_key,
            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            external_ticket: Some(iroh_ticket),
            shared,
            checkpoint_io: Arc::new(Mutex::new(())),
            shutdown: Arc::new(AtomicBool::new(false)),
            handle: None,
        })
    }

    pub fn start(
        signing_key: SigningKey,
        config: WorldConfig,
        bind_addr: &str,
    ) -> std::io::Result<Self> {
        Self::start_inner(signing_key, config, bind_addr, CheckpointStore::default())
    }

    /// Starts a live serverless world host with a disk-backed [`CheckpointStore`]
    /// persisted under `state_dir/checkpoints/`.
    pub fn start_with_state_dir(
        signing_key: SigningKey,
        config: WorldConfig,
        bind_addr: &str,
        state_dir: &Path,
    ) -> std::io::Result<Self> {
        let checkpoints = CheckpointStore::open(state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        Self::start_inner(signing_key, config, bind_addr, checkpoints)
    }

    fn start_inner(
        signing_key: SigningKey,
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
        let host_pubkey = signing_key.verifying_key().to_bytes();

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
            signing_key,
            listen_addr,
            external_ticket: None,
            shared,
            checkpoint_io: Arc::new(Mutex::new(())),
            shutdown,
            handle: Some(handle),
        })
    }

    pub fn listen_addr(&self) -> SocketAddr {
        self.listen_addr
    }

    pub fn ticket(&self) -> EndpointTicket {
        EndpointTicket {
            node_id: self.signing_key.verifying_key().to_bytes(),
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
        if let Some(ref ext) = self.external_ticket {
            InvitePayload::create_signed_with_ticket(&cfg, ext, &self.signing_key, ttl_secs)
        } else {
            let ticket = self.ticket();
            InvitePayload::create_signed(&cfg, &ticket, &self.signing_key, ttl_secs)
        }
    }

    /// Creates a scoped signed invite and registers its signature as explicitly
    /// host-approved so the recipient can enter even if the world is locked.
    /// Cleared automatically whenever `rotate_topic()` is called.
    pub fn create_approved_invite(&self, ttl_secs: Option<u64>) -> InvitePayload {
        let invite = self.create_invite(ttl_secs);
        let sig_hex = hex::encode(invite.signature);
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

    pub fn set_privacy(&self, privacy: InstancePrivacy) {
        let mut guard = self.shared.lock().unwrap();
        guard.doc.config.set_privacy(privacy);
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
        let doc = {
            let guard = self.shared.lock().unwrap();
            guard.doc.clone()
        };
        let bytes = doc.to_json().to_string().into_bytes();
        self.save_checkpoint_bytes(name, automatic, bytes)
    }

    /// Saves raw snapshot bytes (such as a live `LoroWorldDoc` snapshot from
    /// `HostSession`) into the host's disk-backed [`CheckpointStore`].
    pub fn save_checkpoint_bytes(
        &self,
        name: Option<&str>,
        automatic: bool,
        snapshot_bytes: Vec<u8>,
    ) -> Result<CheckpointMeta, String> {
        let (acl_epoch, storage_dir) = {
            let guard = self.shared.lock().unwrap();
            (
                guard.doc.revision,
                guard.checkpoints.storage_dir().map(Path::to_path_buf),
            )
        };
        let now = current_unix_secs();

        let _io_guard = self.checkpoint_io.lock().unwrap();
        let (resolved_name, is_automatic) = match name.map(str::trim).filter(|n| !n.is_empty()) {
            Some(explicit) => (explicit.to_string(), automatic),
            None if automatic => {
                let guard = self.shared.lock().unwrap();
                (guard.checkpoints.next_automatic_name(now), true)
            }
            None => (format!("checkpoint-{now}"), false),
        };

        CheckpointStore::write_blob_atomic(storage_dir.as_deref(), &resolved_name, &snapshot_bytes)
            .map_err(|e| e.to_string())?;

        let pending = {
            let mut guard = self.shared.lock().unwrap();
            guard.checkpoints.commit_saved_in_memory(
                resolved_name,
                acl_epoch,
                now,
                snapshot_bytes,
                is_automatic,
            )
        };

        pending
            .persist_manifest_and_prune()
            .map_err(|e| e.to_string())?;
        Ok(pending.meta)
    }

    /// Loads raw checkpoint snapshot bytes and metadata without mutating `WorldHost` state,
    /// returning `(meta, snapshot_bytes, next_revision)`.
    pub fn get_checkpoint_bytes(
        &self,
        name: &str,
    ) -> Result<(CheckpointMeta, Vec<u8>, u64), String> {
        let (pending, next_revision) = {
            let guard = self.shared.lock().unwrap();
            let pending = guard
                .checkpoints
                .prepare_load(name)
                .ok_or_else(|| format!("checkpoint '{name}' not found"))?;
            let next_revision = guard.doc.revision.max(pending.meta.acl_epoch) + 1;
            (pending, next_revision)
        };
        let meta = pending.meta.clone();
        let bytes = pending.read_bytes().map_err(|e| e.to_string())?;
        Ok((meta, bytes, next_revision))
    }

    /// Advances `WorldHost`'s monotonic revision after a live `HostSession` checkpoint
    /// restore succeeds, preserving current `locked`, `topic_id`, and `owner_pubkey`.
    pub fn record_checkpoint_restore_revision(&self, next_revision: u64) -> u64 {
        let mut guard = self.shared.lock().unwrap();
        guard.doc.revision = guard.doc.revision.max(next_revision);
        guard.doc.revision
    }

    /// Lists all checkpoints stored for the active hosted world.
    pub fn list_checkpoints(&self) -> Vec<CheckpointMeta> {
        self.shared.lock().unwrap().checkpoints.list()
    }

    /// Restores the active hosted world from a named checkpoint while preserving
    /// current access controls (`locked`, `topic_id`, `owner_pubkey`) and monotonically
    /// advancing `revision`.
    pub fn restore_checkpoint(&self, name: &str) -> Result<(CheckpointMeta, WorldDoc), String> {
        let pending = {
            let guard = self.shared.lock().unwrap();
            guard
                .checkpoints
                .prepare_load(name)
                .ok_or_else(|| format!("checkpoint '{name}' not found"))?
        };
        let meta = pending.meta.clone();
        let bytes = pending.read_bytes().map_err(|e| e.to_string())?;
        let text = String::from_utf8(bytes)
            .map_err(|e| format!("invalid checkpoint UTF-8 payload: {e}"))?;
        let parsed: Value =
            serde_json::from_str(&text).map_err(|e| format!("invalid checkpoint JSON: {e}"))?;
        let mut restored = parse_synced_world_doc(Some(&parsed)).map_err(|e| e.to_string())?;

        {
            let mut guard = self.shared.lock().unwrap();
            // Preserve current host access controls and monotonic revision across rollback.
            restored.config.locked = guard.doc.config.locked;
            restored.config.privacy = guard.doc.config.privacy;
            restored.config.max_peers = guard.doc.config.max_peers;
            restored.config.topic_id = guard.doc.config.topic_id;
            restored.config.owner_pubkey = guard.doc.config.owner_pubkey;
            restored.revision = guard.doc.revision.max(restored.revision) + 1;

            guard.doc = restored.clone();
        }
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
    host_pubkey: [u8; 32],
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
    host_pubkey: [u8; 32],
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

    let req: Value = match serde_json::from_str(line.trim()) {
        Ok(v) => v,
        Err(_) => {
            let _ = send_json_line(
                stream,
                &json!({
                    "status": "error",
                    "code": "malformed",
                }),
            );
            return;
        }
    };

    let version = req.get("version").and_then(Value::as_u64).unwrap_or(0) as u32;
    if version != INVITE_PROTOCOL_VERSION {
        let _ = send_json_line(
            stream,
            &json!({
                "status": "error",
                "code": "version_mismatch",
            }),
        );
        return;
    }

    let req_topic = req.get("topic_id").and_then(Value::as_str);
    let req_invite_sig = req.get("invite_sig").and_then(Value::as_str);
    let guest_name = req
        .get("guest_name")
        .and_then(Value::as_str)
        .unwrap_or("Explorer")
        .to_string();

    let mut guard = shared.lock().unwrap();
    // If a signed invite specified a TopicId, enforce exact match (reject rotated topics).
    if let Some(topic_hex) = req_topic {
        if topic_hex != guard.doc.config.topic_hex() {
            let _ = send_json_line(
                stream,
                &json!({
                    "status": "error",
                    "code": "topic_rotated",
                }),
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
                &json!({
                    "status": "error",
                    "code": "world_locked",
                }),
            );
            return;
        }
    }

    let guest_label = format!("{guest_name} ({peer_addr})");
    if !guard.connected_guests.contains(&guest_label) {
        guard.connected_guests.push(guest_label);
    }

    let resp = json!({
        "status": "ok",
        "host_pubkey": hex::encode(host_pubkey),
        "doc": guard.doc.to_json(),
    });
    let _ = send_json_line(stream, &resp);
}

fn send_json_line(stream: &mut TcpStream, val: &Value) -> std::io::Result<()> {
    writeln!(stream, "{val}")?;
    stream.flush()
}

/// Validates an invite link or raw ticket and dials the host to sync `WorldDoc`.
pub fn join_world_from_input(raw_input: &str, guest_name: &str) -> Result<WorldDoc, JoinError> {
    let parsed = parse_join_input(raw_input)?;
    match parsed {
        JoinInput::Invite(invite) => {
            let ticket = invite.decoded_ticket()?;
            let sig_hex = hex::encode(invite.signature);
            dial_host_with_invite_sig(&ticket, Some(&invite.topic_id), Some(&sig_hex), guest_name)
        }
        JoinInput::LegacyInvite(legacy) => {
            let ticket = EndpointTicket::decode(&legacy.ticket)?;
            dial_host(&ticket, None, guest_name)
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

    let mut req_map = Map::new();
    req_map.insert("version".into(), json!(INVITE_PROTOCOL_VERSION));
    req_map.insert("guest_name".into(), json!(guest_name));
    if let Some(topic) = expected_topic {
        req_map.insert("topic_id".into(), json!(hex::encode(topic)));
    }
    if let Some(sig) = invite_sig {
        req_map.insert("invite_sig".into(), json!(sig));
    }
    send_json_line(&mut stream, &Value::Object(req_map))
        .map_err(|e| JoinError::ConnectionFailed(e.to_string()))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| JoinError::ConnectionFailed(e.to_string()))?;
    let resp: Value = serde_json::from_str(line.trim())
        .map_err(|e| JoinError::ProtocolMismatch(format!("invalid response JSON: {e}")))?;

    match resp.get("status").and_then(Value::as_str) {
        Some("ok") => {
            let host_pk_hex = resp
                .get("host_pubkey")
                .and_then(Value::as_str)
                .ok_or_else(|| JoinError::ProtocolMismatch("missing host_pubkey".into()))?;
            let host_pk_bytes = hex::decode(host_pk_hex)
                .map_err(|_| JoinError::ProtocolMismatch("invalid host_pubkey hex".into()))?;
            if host_pk_bytes.as_slice() != ticket.node_id.as_slice() {
                return Err(JoinError::HostKeyMismatch);
            }
            parse_synced_world_doc(resp.get("doc"))
        }
        Some("error") => match resp.get("code").and_then(Value::as_str) {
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

fn parse_synced_world_doc(doc_val: Option<&Value>) -> Result<WorldDoc, JoinError> {
    let doc = doc_val.ok_or_else(|| JoinError::ProtocolMismatch("missing world doc".into()))?;
    let w = doc
        .get("world")
        .ok_or_else(|| JoinError::ProtocolMismatch("missing world config".into()))?;

    let world_name = w
        .get("world_name")
        .and_then(Value::as_str)
        .ok_or_else(|| JoinError::ProtocolMismatch("missing world_name".into()))?
        .to_string();
    let manifold = w
        .get("manifold")
        .and_then(Value::as_str)
        .and_then(ManifoldKind::from_str_loose)
        .ok_or_else(|| JoinError::ProtocolMismatch("invalid manifold".into()))?;
    let radius = w
        .get("radius")
        .and_then(Value::as_f64)
        .ok_or_else(|| JoinError::ProtocolMismatch("missing radius".into()))?;
    let world_seed = w
        .get("world_seed")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| JoinError::ProtocolMismatch("missing world_seed".into()))?;
    let gen_version = w.get("gen_version").and_then(Value::as_u64).unwrap_or(1) as u32;
    let topic_id: TopicId = w
        .get("topic_id")
        .and_then(Value::as_str)
        .and_then(|h| hex::decode(h).ok())
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| JoinError::ProtocolMismatch("invalid topic_id".into()))?;
    let owner_pubkey: [u8; 32] = w
        .get("owner_pubkey")
        .and_then(Value::as_str)
        .and_then(|h| hex::decode(h).ok())
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| JoinError::ProtocolMismatch("invalid owner_pubkey".into()))?;
    let locked = w.get("locked").and_then(Value::as_bool).unwrap_or(false);
    let privacy = w
        .get("privacy")
        .and_then(Value::as_str)
        .and_then(InstancePrivacy::from_str_loose)
        .unwrap_or(InstancePrivacy::InviteOnly);
    let max_peers = w
        .get("max_peers")
        .and_then(Value::as_u64)
        .map(|n| (n as usize).clamp(MIN_MAX_PEERS, MAX_MAX_PEERS))
        .unwrap_or(DEFAULT_MAX_PEERS);
    let revision = doc.get("revision").and_then(Value::as_u64).unwrap_or(1);

    let mut scene_objects = std::collections::BTreeMap::new();
    if let Some(scene) = doc.get("scene").and_then(Value::as_object) {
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
            privacy,
            max_peers,
        },
        scene_objects,
        revision,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::rngs::OsRng;

    #[test]
    fn host_and_guest_join_sync_and_access_controls() {
        let kp = SigningKey::generate(&mut OsRng);
        let pubkey = kp.verifying_key().to_bytes();
        let cfg =
            WorldConfig::new_random("Emerald Ring", ManifoldKind::Ring, 120.0, pubkey).unwrap();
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
        let kp = SigningKey::generate(&mut OsRng);
        let host_pubkey = kp.verifying_key().to_bytes();
        let cfg =
            WorldConfig::new_random("Delay Test", ManifoldKind::Sphere, 64.0, host_pubkey).unwrap();
        let topic_hex = hex::encode(cfg.topic_id);
        let shared = Arc::new(Mutex::new(HostSharedState {
            doc: WorldDoc::new(cfg),
            connected_guests: Vec::new(),
            checkpoints: CheckpointStore::default(),
            approved_invite_sigs: HashSet::new(),
        }));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            thread::sleep(Duration::from_millis(40));
            let req = json!({
                "version": INVITE_PROTOCOL_VERSION,
                "guest_name": "DelayedGuest",
                "topic_id": topic_hex,
            });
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
        let resp: Value =
            serde_json::from_str(resp_line.trim()).expect("host should return valid JSON response");
        assert_eq!(resp.get("status").and_then(Value::as_str), Some("ok"));
    }

    #[test]
    fn guest_handshake_and_list_checkpoints_do_not_block_during_slow_disk_write() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let state_dir = std::env::temp_dir().join(format!(
            "worlds-core-slow-io-test-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&state_dir).unwrap();

        let kp = SigningKey::generate(&mut OsRng);
        let pubkey = kp.verifying_key().to_bytes();
        let cfg = WorldConfig::new_random("Responsive World", ManifoldKind::Sphere, 64.0, pubkey)
            .unwrap();
        let host =
            Arc::new(WorldHost::start_with_state_dir(kp, cfg, "127.0.0.1:0", &state_dir).unwrap());
        host.upsert_scene_object("monument", "initial");
        let invite_uri = host.create_invite(Some(3600)).to_custom_uri();

        // Hold checkpoint_io to simulate a slow write_atomic / sync_all disk write.
        let (io_entered_tx, io_entered_rx) = std::sync::mpsc::channel();
        let (io_release_tx, io_release_rx) = std::sync::mpsc::channel();
        let io_lock = Arc::clone(&host.checkpoint_io);
        let blocker = thread::spawn(move || {
            let _guard = io_lock.lock().unwrap();
            io_entered_tx.send(()).unwrap();
            let _ = io_release_rx.recv_timeout(Duration::from_secs(5));
        });
        io_entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        // Start save_checkpoint on a worker thread; it clones WorldDoc and releases
        // WorldHost::shared before waiting on checkpoint_io for disk I/O.
        let host_for_save = Arc::clone(&host);
        let save_handle = thread::spawn(move || host_for_save.save_checkpoint(Some("slow"), false));

        // Give the save thread a moment to reach checkpoint_io.
        thread::sleep(Duration::from_millis(20));

        // Both list_checkpoints and a live guest handshake must complete immediately
        // without blocking on the simulated slow disk write.
        let start = std::time::Instant::now();
        let listed = host.list_checkpoints();
        let list_elapsed = start.elapsed();
        assert!(listed.is_empty());
        assert!(
            list_elapsed < Duration::from_millis(50),
            "list_checkpoints blocked during slow checkpoint disk I/O: {list_elapsed:?}"
        );

        let hs_start = std::time::Instant::now();
        let synced = join_world_from_input(&invite_uri, "ResponsiveGuest").unwrap();
        let hs_elapsed = hs_start.elapsed();
        assert_eq!(synced.config.world_name, "Responsive World");
        assert!(
            hs_elapsed < Duration::from_millis(250),
            "guest handshake blocked during slow checkpoint disk I/O: {hs_elapsed:?}"
        );

        // Release the simulated slow disk write and verify the checkpoint completes cleanly.
        io_release_tx.send(()).unwrap();
        blocker.join().unwrap();
        let meta = save_handle.join().unwrap().unwrap();
        assert_eq!(meta.name, "slow");
        assert_eq!(host.list_checkpoints().len(), 1);

        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn concurrent_checkpoint_saves_produce_valid_index_and_synced_blobs() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let state_dir = std::env::temp_dir().join(format!(
            "worlds-core-concurrent-cp-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&state_dir).unwrap();

        let kp = SigningKey::generate(&mut OsRng);
        let pubkey = kp.verifying_key().to_bytes();
        let cfg =
            WorldConfig::new_random("Stress World", ManifoldKind::Sphere, 64.0, pubkey).unwrap();
        let host =
            Arc::new(WorldHost::start_with_state_dir(kp, cfg, "127.0.0.1:0", &state_dir).unwrap());

        let mut handles = Vec::new();
        for t in 0..4usize {
            let h = Arc::clone(&host);
            handles.push(thread::spawn(move || {
                for i in 0..4usize {
                    h.upsert_scene_object(format!("obj-{t}-{i}"), format!("val-{t}-{i}"));
                    if i % 2 == 0 {
                        h.save_checkpoint(Some(&format!("manual-{t}-{i}")), false)
                            .expect("manual save");
                    } else {
                        h.save_checkpoint(None, true).expect("auto save");
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }

        // Reload from disk and verify index.json is valid and every entry has a synced blob.
        let reloaded = CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS)
            .expect("reload checkpoint store from disk");
        let list = reloaded.list();
        assert_eq!(list.len(), 16);
        let cp_dir = state_dir.join(crate::identity::CHECKPOINTS_DIR);
        for meta in &list {
            let blob_path = cp_dir.join(&meta.file_name);
            assert!(blob_path.exists(), "missing blob {}", meta.file_name);
            let bytes = std::fs::read(&blob_path).unwrap();
            assert!(!bytes.is_empty());
            let parsed: Value =
                serde_json::from_slice(&bytes).expect("blob must be valid synced JSON");
            assert!(parsed.get("world").is_some());
        }

        let _ = std::fs::remove_dir_all(&state_dir);
    }
}
