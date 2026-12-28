//! `worlds-lobby`: Built-in Starter Lobby HTTP server, single-instance IPC launcher,
//! persistent identity & history manager, real `iroh` world host, managed 3D client
//! launcher, OS `linkpoint://join` custom URI handler, and P2P DID-signed social graph
//! (`friends.json`, `iroh` presence beacons, Join Friend, Request Invite).

mod directory;

use directory::{
    default_directory_timeout, default_tile_max_bytes, feeds_list_json, fetch_and_merge_directory,
    parse_directory_query, parse_query_string, proxy_map_tile, DirectoryManager,
};
use ed25519_dalek::SigningKey;
use iroh::EndpointId;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use worlds_core::history::{SavedWorldEntry, WorldHistoryStore};
use worlds_core::identity::{
    decode_did_key, encode_did_key, sanitize_profile_text, HostedWorldPersister, Identity,
    PersistentDeviceIdentity, PlayerProfile, MAX_PROFILE_BIO_LEN, PROFILE_JSON_FILE, SAFETY_FILE,
};
use worlds_core::ipc::{default_ipc_socket_path, try_forward_uri, IpcServer};
use worlds_core::manifold::Manifold;
use worlds_core::net::{
    bind_host_with_key, bind_local_with_key, HostAdmissionPolicy, HostSession, MAX_PEERS,
};
use worlds_core::report::{
    deliver_report_http, deliver_report_https, ReportCategory, ReportTargetType, SignedAbuseReport,
};
use worlds_core::safety::{
    format_ed25519_key, parse_ed25519_key, AvatarOverride, AvatarRenderMode, PeerSafetyStore,
};
use worlds_core::signed_invite::{
    parse_join_input, InvitePayload, JoinInput, DEFAULT_HTTPS_FALLBACK_BASE, RAW_TICKET_PREFIX,
};
use worlds_core::social::{PresenceStatus, SocialNode, MAX_SOCIAL_NAME_LEN};
use worlds_core::terrain::PlanetParams;
use worlds_core::transport::{join_world_from_input, WorldHost};
use worlds_core::world::{
    InstancePrivacy, ManifoldKind, WorldConfig, WorldDoc, DEFAULT_WORLD_RADIUS_METERS,
};
use worlds_core::world_doc::WorldDoc as LoroWorldDoc;
use worlds_core::CheckpointMeta;

const MAX_AVATAR_PRESET_IDX: usize = 2;

const LOBBY_UI_HTML: &str = include_str!("ui.html");
const INVITE_FALLBACK_HTML: &str = include_str!("../../web/invite/index.html");
const NO_REPORT_ENDPOINT_ERROR: &str =
    "No moderation report endpoint is configured. Pass --report-endpoint <URL> or set LINKPOINT_REPORT_ENDPOINT to submit signed abuse reports.";
const SHARED_INVITE_VERIFIER_JS: &str = include_str!("../../web/shared/invite-verifier.js");
const SHARED_CLIPBOARD_JS: &str = include_str!("../../web/shared/clipboard.js");
const CLIENT_BINARY_NAME: &str = if cfg!(windows) {
    "linkpoint-worlds.exe"
} else {
    "linkpoint-worlds"
};

struct ManagedClient {
    child: Option<Child>,
    status: String,
}

impl ManagedClient {
    fn none(status: impl Into<String>) -> Self {
        Self {
            child: None,
            status: status.into(),
        }
    }

    fn spawn(client_bin_override: Option<&Path>, launch_enabled: bool, args: &[String]) -> Self {
        if !launch_enabled {
            return Self::none("3D client launch disabled (--no-launch-client)");
        }
        let Some(bin) = resolve_client_binary(client_bin_override) else {
            return Self::none(
                "3D client binary not found on PATH or beside worlds-lobby; world is still live.",
            );
        };
        match Command::new(&bin).args(args).spawn() {
            Ok(child) => {
                let pid = child.id();
                Self {
                    child: Some(child),
                    status: format!("Running (PID {pid})"),
                }
            }
            Err(e) => Self::none(format!("Could not launch 3D client ({e})")),
        }
    }

    fn poll_status(&mut self) -> String {
        if let Some(child) = &mut self.child {
            match child.try_wait() {
                Ok(Some(code)) => {
                    self.child = None;
                    self.status = format!("Exited ({code})");
                }
                Ok(None) => {}
                Err(e) => {
                    self.status = format!("Status unavailable ({e})");
                }
            }
        }
        self.status.clone()
    }

    fn stop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
            self.status = "Stopped".to_string();
        }
    }
}

impl Drop for ManagedClient {
    fn drop(&mut self) {
        self.stop();
    }
}

enum ActiveSession {
    Hosting {
        host: Arc<WorldHost>,
        host_session: Option<HostSession>,
        persister: Option<HostedWorldPersister>,
        invite: Box<InvitePayload>,
        client: ManagedClient,
    },
    Joined {
        doc: WorldDoc,
        invite_uri: String,
        client: ManagedClient,
    },
}

fn hosted_client_args(ticket: &str) -> Vec<String> {
    vec!["join".to_string(), ticket.to_string()]
}

struct PendingDeepLink {
    raw_uri: String,
    kind: &'static str,
    preview: Option<Value>,
    host_fingerprint: Option<String>,
    error: Option<String>,
}

struct LobbyState {
    runtime: Arc<tokio::runtime::Runtime>,
    identity: Identity,
    signing_key: SigningKey,
    root_did: String,
    endpoint_id: String,
    display_name: String,
    profile: PlayerProfile,
    https_fallback_base: String,
    state_dir: PathBuf,
    safety_path: PathBuf,
    report_endpoint: Option<String>,
    client_bin: Option<PathBuf>,
    launch_client: bool,
    local_social: bool,
    session: Option<ActiveSession>,
    pending_deep_link: Option<PendingDeepLink>,
    history: WorldHistoryStore,
    safety: Arc<PeerSafetyStore>,
    directory: DirectoryManager,
    social: Arc<SocialNode>,
}

impl LobbyState {
    fn new(
        state_dir: PathBuf,
        display_name: Option<String>,
        history_path: PathBuf,
        https_fallback_base: String,
        client_bin: Option<PathBuf>,
        launch_client: bool,
        local_social: bool,
    ) -> Result<Self, String> {
        let identity = Identity::load_or_create(&state_dir, display_name.as_deref())
            .map_err(|e| format!("failed to load persistent identity: {e}"))?;
        let persistent = PersistentDeviceIdentity::load_or_create(&state_dir, "worlds-lobby")
            .map_err(|e| format!("failed to load persistent federated device identity: {e}"))?;
        let signing_key = identity.to_signing_key();
        let resolved_name = identity.display_name.clone();
        let profile = identity.profile.clone();

        let safety_path = state_dir.join(SAFETY_FILE);
        let safety = if safety_path.exists() {
            PeerSafetyStore::load_from_federated_vault(&safety_path)
                .unwrap_or_else(|_| PeerSafetyStore::new())
        } else {
            PeerSafetyStore::new()
        };
        let safety = Arc::new(safety);

        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .map_err(|e| format!("failed to initialize async network runtime: {e}"))?,
        );

        let social = runtime
            .block_on(SocialNode::start_default(
                &identity,
                &state_dir,
                Arc::clone(&safety),
                local_social,
            ))
            .map_err(|e| format!("failed to start iroh social node: {e}"))?;

        let directory = DirectoryManager::load_or_default(&state_dir);

        Ok(Self {
            runtime,
            identity,
            signing_key,
            root_did: persistent.root_did().to_string(),
            endpoint_id: persistent.endpoint_id(),
            display_name: resolved_name,
            profile,
            https_fallback_base,
            state_dir,
            safety_path,
            report_endpoint: None,
            client_bin,
            launch_client,
            local_social,
            session: None,
            pending_deep_link: None,
            history: WorldHistoryStore::load_or_empty(history_path),
            safety,
            directory,
            social: Arc::new(social),
        })
    }

    fn with_report_endpoint(mut self, report_endpoint: Option<String>) -> Self {
        self.report_endpoint = report_endpoint
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        self
    }

    fn append_client_safety_args(&self, args: &mut Vec<String>) {
        args.push("--safety-vault".to_string());
        args.push(self.safety_path.to_string_lossy().to_string());
        if let Some(ref endpoint) = self.report_endpoint {
            args.push("--report-endpoint".to_string());
            args.push(endpoint.clone());
        }
    }

    fn clear_session(&mut self) {
        if let Some(mut session) = self.session.take() {
            match &mut session {
                ActiveSession::Hosting {
                    host_session,
                    persister,
                    client,
                    ..
                } => {
                    client.stop();
                    if let Some(hs) = host_session.take() {
                        self.runtime.block_on(hs.shutdown());
                    }
                    if let Some(p) = persister.take() {
                        let _ = self.runtime.block_on(p.flush());
                    }
                }
                ActiveSession::Joined { client, .. } => {
                    client.stop();
                }
            }
        }
    }

    fn queue_deep_link(&mut self, uri: String) {
        match parse_join_input(&uri) {
            Ok(JoinInput::Invite(invite)) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    kind: "invite",
                    preview: Some(invite.to_preview_json()),
                    host_fingerprint: Some(hex::encode(&invite.host_pubkey[..8])),
                    error: None,
                });
            }
            Ok(JoinInput::LegacyInvite(legacy)) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    kind: "legacy_invite",
                    preview: Some(legacy.to_preview_json()),
                    host_fingerprint: None,
                    error: None,
                });
            }
            Ok(JoinInput::RawTicket(ticket)) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    kind: "raw_ticket",
                    preview: None,
                    host_fingerprint: Some(hex::encode(&ticket.node_id[..8])),
                    error: None,
                });
            }
            Err(e) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    kind: "invalid",
                    preview: None,
                    host_fingerprint: None,
                    error: Some(e.to_string()),
                });
            }
        }
    }

    fn state_json_string(&mut self) -> String {
        let fallback_base = self.https_fallback_base.clone();
        let (session_val, invite_val) = match &mut self.session {
            Some(ActiveSession::Hosting {
                host,
                host_session,
                invite,
                client,
                ..
            }) => {
                let config = host.current_config();
                let (peers, banned_peers) = match host_session.as_ref() {
                    Some(hs) => {
                        let peers = self.runtime.block_on(hs.list_peers());
                        let banned: Vec<String> = self
                            .runtime
                            .block_on(hs.banned_peers())
                            .into_iter()
                            .map(|id| id.to_string())
                            .collect();
                        (peers, banned)
                    }
                    None => (Vec::new(), Vec::new()),
                };
                let peer_count = peers.len();
                let client_status = client.poll_status();
                let checkpoints: Vec<Value> = host
                    .list_checkpoints()
                    .iter()
                    .map(checkpoint_meta_to_json)
                    .collect();
                let s = json!({
                    "role": "host",
                    "world": config.to_json(),
                    "peer_count": peer_count,
                    "peers": peers,
                    "banned_peers": banned_peers,
                    "client_status": client_status,
                    "checkpoints": checkpoints,
                });
                let inv = json!({
                    "custom_uri": invite.to_custom_uri(),
                    "https_url": invite.to_https_url(&fallback_base),
                    "raw_ticket": invite.ticket,
                });
                (s, inv)
            }
            Some(ActiveSession::Joined {
                doc,
                invite_uri,
                client,
            }) => {
                let client_status = client.poll_status();
                let s = json!({
                    "role": "guest",
                    "world": doc.config.to_json(),
                    "client_status": client_status,
                });
                let inv = json!({
                    "custom_uri": invite_uri,
                    "https_url": invite_uri,
                    "raw_ticket": "",
                });
                (s, inv)
            }
            None => (Value::Null, Value::Null),
        };

        let pending_val = match &self.pending_deep_link {
            Some(p) => json!({
                "raw_uri": p.raw_uri,
                "kind": p.kind,
                "valid": p.error.is_none(),
                "preview": p.preview,
                "host_fingerprint": p.host_fingerprint,
                "error": p.error,
            }),
            None => Value::Null,
        };

        let fingerprint = hex::encode(&self.signing_key.verifying_key().as_bytes()[..8]);
        let social_snap = self.social.snapshot();
        json!({
            "identity_fingerprint": fingerprint,
            "root_did": self.root_did,
            "endpoint_id": self.endpoint_id,
            "session": session_val,
            "invite": invite_val,
            "pending_deep_link": pending_val,
            "history": self.history.to_json(),
            "did": social_snap.did,
            "display_name": social_snap.display_name,
            "bio": self.profile.bio,
            "default_avatar_preset_idx": self.profile.default_avatar_preset_idx,
            "friend_code": social_snap.friend_code,
            "presence_status": serde_json::to_value(social_snap.presence_status)
                .unwrap_or_else(|_| Value::String("online".into())),
            "friends": serde_json::to_value(&social_snap.friends).unwrap_or_else(|_| json!([])),
            "pending_friend_requests": serde_json::to_value(&social_snap.pending_friend_requests)
                .unwrap_or_else(|_| json!([])),
            "pending_invite_requests": serde_json::to_value(&social_snap.pending_invite_requests)
                .unwrap_or_else(|_| json!([])),
            "received_invites": serde_json::to_value(&social_snap.received_invites)
                .unwrap_or_else(|_| json!([])),
            "blocked_peers": serde_json::to_value(&social_snap.blocked_peers)
                .unwrap_or_else(|_| json!([])),
        })
        .to_string()
    }
}

#[derive(Debug, PartialEq, Eq)]
struct CliOptions {
    port: u16,
    ipc_socket: PathBuf,
    state_dir: PathBuf,
    display_name: Option<String>,
    history_file: PathBuf,
    fallback_base: String,
    incoming_uri: Option<String>,
    register_uri_mode: bool,
    client_bin: Option<PathBuf>,
    launch_client: bool,
    local_social: bool,
    report_endpoint: Option<String>,
}

/// Returns a persistent, user-scoped OS application data directory (never `env::temp_dir()`).
fn default_data_dir() -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        if let Some(home) = env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("Linkpoint Worlds");
        }
    }
    #[cfg(windows)]
    {
        if let Some(appdata) = env::var_os("APPDATA").or_else(|| env::var_os("LOCALAPPDATA")) {
            return PathBuf::from(appdata).join("Linkpoint Worlds");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("linkpoint-worlds");
        }
        if let Some(home) = env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("linkpoint-worlds");
        }
    }
    worlds_core::identity::default_state_dir()
}

fn is_uri_or_ticket_arg(arg: &str) -> bool {
    arg.starts_with("linkpoint://")
        || arg.starts_with("https://")
        || arg.starts_with("http://")
        || arg.starts_with(RAW_TICKET_PREFIX)
        || arg.starts_with("endpoint")
}

fn parse_cli() -> CliOptions {
    parse_cli_from(env::args().skip(1))
}

fn parse_cli_from<I>(iter: I) -> CliOptions
where
    I: IntoIterator<Item = String>,
{
    let mut port: u16 = 7878;
    let mut ipc_socket = default_ipc_socket_path();
    let mut state_dir = env::var_os("LINKPOINT_WORLDS_STATE_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);
    let mut display_name: Option<String> = None;
    let mut history_file_override: Option<PathBuf> = None;
    let mut fallback_base = DEFAULT_HTTPS_FALLBACK_BASE.to_string();
    let mut incoming_uri: Option<String> = None;
    let mut register_uri_mode = false;
    let mut client_bin: Option<PathBuf> = None;
    let mut launch_client = true;
    let mut local_social = false;
    let mut report_endpoint: Option<String> = None;

    let mut args = iter.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "register-uri" => register_uri_mode = true,
            "--local-social" => local_social = true,
            "--report-endpoint" => {
                if let Some(u) = args.next() {
                    report_endpoint = Some(u);
                }
            }
            "--port" => {
                if let Some(p) = args.next().and_then(|s| s.parse::<u16>().ok()) {
                    port = p;
                }
            }
            "--ipc-socket" => {
                if let Some(p) = args.next() {
                    ipc_socket = PathBuf::from(p);
                }
            }
            "--state-dir" | "--state" => {
                if let Some(p) = args.next() {
                    state_dir = PathBuf::from(p);
                }
            }
            "--display-name" => {
                if let Some(n) = args.next() {
                    display_name = Some(n);
                }
            }
            "--history-file" => {
                if let Some(p) = args.next() {
                    history_file_override = Some(PathBuf::from(p));
                }
            }
            "--fallback-base" => {
                if let Some(u) = args.next() {
                    fallback_base = u;
                }
            }
            "--deep-link" => {
                if let Some(uri) = args.next() {
                    incoming_uri = Some(uri);
                }
            }
            "--client-bin" => {
                if let Some(p) = args.next() {
                    client_bin = Some(PathBuf::from(p));
                }
            }
            "--no-launch-client" => {
                launch_client = false;
            }
            other => {
                if let Some(uri) = other.strip_prefix("--deep-link=") {
                    if !uri.is_empty() {
                        incoming_uri = Some(uri.to_string());
                    }
                } else if is_uri_or_ticket_arg(other) {
                    incoming_uri = Some(other.to_string());
                }
            }
        }
    }

    let history_file =
        history_file_override.unwrap_or_else(|| state_dir.join("linkpoint-worlds-history.json"));
    let report_endpoint = report_endpoint
        .or_else(|| env::var("LINKPOINT_REPORT_ENDPOINT").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    CliOptions {
        port,
        ipc_socket,
        state_dir,
        display_name,
        history_file,
        fallback_base,
        incoming_uri,
        register_uri_mode,
        client_bin,
        launch_client,
        local_social,
        report_endpoint,
    }
}

fn resolve_client_binary(override_path: Option<&Path>) -> Option<PathBuf> {
    if let Some(path) = override_path {
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(CLIENT_BINARY_NAME);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    if let Some(path_var) = env::var_os("PATH") {
        for dir in env::split_paths(&path_var) {
            let candidate = dir.join(CLIENT_BINARY_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Binds a real `iroh` endpoint using the persistent identity key via `bind_host_with_key`,
/// falling back to a local `iroh` endpoint if `local_only` is set or external relays are
/// unreachable (e.g. offline/sandbox/CI).
async fn bind_iroh_host_endpoint(
    secret: iroh::SecretKey,
    local_only: bool,
) -> Result<iroh::Endpoint, String> {
    if !local_only {
        if let Ok(Ok(ep)) = tokio::time::timeout(
            Duration::from_secs(4),
            bind_host_with_key(Some(secret.clone())),
        )
        .await
        {
            return Ok(ep);
        }
    }

    match bind_local_with_key(Some(secret.clone())).await {
        Ok(ep) => Ok(ep),
        Err(_) => {
            // Fallback to an ephemeral localhost port if 18806 is already bound.
            iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
                .alpns(vec![worlds_core::net::ALPN.to_vec()])
                .relay_mode(iroh::RelayMode::Disabled)
                .secret_key(secret)
                .bind_addr((std::net::Ipv4Addr::LOCALHOST, 0))
                .map_err(|e| format!("failed to configure local iroh endpoint: {e}"))?
                .bind()
                .await
                .map_err(|e| format!("failed to bind local iroh endpoint: {e}"))
        }
    }
}

fn print_uri_registration_instructions() {
    let exe = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "worlds-lobby".into());
    println!("Linkpoint Worlds custom URI scheme registration (`linkpoint://join`)");
    println!("Executable: {exe}");
    println!("See packaging/uri-handlers/ for desktop (Linux/macOS/Windows) and mobile (Android/iOS) manifests.");
}

fn main() {
    let opts = parse_cli();

    if opts.register_uri_mode {
        print_uri_registration_instructions();
        return;
    }

    // Single-instance check: if an incoming URI was passed and a running instance exists,
    // forward it over IPC and exit cleanly without spawning a second window.
    if let Some(ref uri) = opts.incoming_uri {
        match try_forward_uri(&opts.ipc_socket, uri) {
            Ok(Some(resp)) => {
                println!(
                    "Forwarded invite link to running Linkpoint Worlds instance: {}",
                    resp.message
                );
                return;
            }
            Ok(None) => {}
            Err(e) => {
                eprintln!("IPC check warning: {e}");
            }
        }
    }

    let (_ipc_server, ipc_rx) = match IpcServer::start(&opts.ipc_socket) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("Failed to start single-instance IPC listener: {e}");
            std::process::exit(1);
        }
    };

    let lobby_state = match LobbyState::new(
        opts.state_dir.clone(),
        opts.display_name,
        opts.history_file.clone(),
        opts.fallback_base,
        opts.client_bin,
        opts.launch_client,
        opts.local_social,
    ) {
        Ok(s) => s.with_report_endpoint(opts.report_endpoint),
        Err(e) => {
            eprintln!("Failed to initialize Linkpoint Worlds lobby: {e}");
            std::process::exit(1);
        }
    };
    let state = Arc::new(Mutex::new(lobby_state));

    if let Some(uri) = opts.incoming_uri {
        state.lock().unwrap().queue_deep_link(uri);
    }

    // Forward incoming IPC deep links into the running lobby state
    let ipc_state = Arc::clone(&state);
    thread::spawn(move || {
        while let Ok(uri) = ipc_rx.recv() {
            ipc_state.lock().unwrap().queue_deep_link(uri);
        }
    });

    let bind_addr = format!("127.0.0.1:{}", opts.port);
    let listener = TcpListener::bind(&bind_addr).expect("failed to bind lobby HTTP server");
    let local_addr = listener.local_addr().unwrap();
    {
        let guard = state.lock().unwrap();
        println!("Linkpoint Worlds Starter Lobby listening on http://{local_addr}");
        println!("Data directory: {}", opts.state_dir.display());
        println!("Identity DID: {}", guard.social.did());
        println!("IPC socket: {}", opts.ipc_socket.display());
    }

    for stream in listener.incoming().flatten() {
        let st = Arc::clone(&state);
        thread::spawn(move || {
            handle_http_client(stream, st);
        });
    }
}

fn handle_http_client(mut stream: TcpStream, state: Arc<Mutex<LobbyState>>) {
    let cloned = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(cloned);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.is_empty() {
        return;
    }

    let parts: Vec<&str> = request_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let (path, raw_query) = match parts[1].split_once('?') {
        Some((p, q)) => (p, q),
        None => (parts[1], ""),
    };
    let query_params = parse_query_string(raw_query);

    let mut content_length: usize = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).is_err() {
            return;
        }
        let trimmed = header.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_length = v.trim().parse().unwrap_or(0).min(262_144);
            }
        }
    }

    let mut body = vec![0u8; content_length];
    if content_length > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }
    let body_str = String::from_utf8_lossy(&body).to_string();

    match (method, path) {
        ("GET", "/") => send_http(&mut stream, 200, "text/html; charset=utf-8", LOBBY_UI_HTML),
        ("GET", "/invite") | ("GET", "/join") => send_http(
            &mut stream,
            200,
            "text/html; charset=utf-8",
            INVITE_FALLBACK_HTML,
        ),
        ("GET", "/shared/invite-verifier.js") => send_http(
            &mut stream,
            200,
            "application/javascript; charset=utf-8",
            SHARED_INVITE_VERIFIER_JS,
        ),
        ("GET", "/shared/clipboard.js") => send_http(
            &mut stream,
            200,
            "application/javascript; charset=utf-8",
            SHARED_CLIPBOARD_JS,
        ),
        ("GET", "/api/state") => {
            let payload = state.lock().unwrap().state_json_string();
            send_http(&mut stream, 200, "application/json", &payload);
        }
        ("POST", "/api/profile") => {
            let resp = handle_api_profile(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/host") => {
            let resp = handle_api_host(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/preview") => {
            let resp = handle_api_preview(&body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/join") => {
            let resp = handle_api_join(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/rotate-topic") => {
            let resp = handle_api_rotate_topic(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/lock") => {
            let resp = handle_api_lock(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/privacy") => {
            let resp = handle_api_privacy(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/moderation/kick") => {
            let resp = handle_api_moderation_kick(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/moderation/ban") => {
            let resp = handle_api_moderation_ban(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/leave") => {
            let (social, rt) = {
                let mut guard = state.lock().unwrap();
                guard.clear_session();
                (Arc::clone(&guard.social), Arc::clone(&guard.runtime))
            };
            rt.block_on(social.set_hosted_world(None));
            send_http(
                &mut stream,
                200,
                "application/json",
                &json!({ "ok": true }).to_string(),
            );
        }
        ("POST", "/api/bookmark") => {
            let resp = handle_api_bookmark(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/ipc/confirm") => {
            let resp = handle_api_ipc_confirm(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/ipc/dismiss") => {
            state.lock().unwrap().pending_deep_link = None;
            send_http(
                &mut stream,
                200,
                "application/json",
                &json!({ "ok": true }).to_string(),
            );
        }
        ("GET", "/api/checkpoints") => {
            let resp = handle_api_checkpoints_list(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/checkpoints/save") => {
            let resp = handle_api_checkpoints_save(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/checkpoints/restore") => {
            let resp = handle_api_checkpoints_restore(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/social/status") => {
            let resp = handle_api_social_status(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/friend-request") => {
            let resp = handle_api_social_friend_request(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/friend-accept") => {
            let resp = handle_api_social_friend_accept(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/friend-reject") => {
            let resp = handle_api_social_friend_reject(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/friend-remove") => {
            let resp = handle_api_social_friend_remove(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/join-friend") => {
            let resp = handle_api_social_join_friend(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/request-invite") => {
            let resp = handle_api_social_request_invite(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/invite-respond") => {
            let resp = handle_api_social_invite_respond(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/accept-received-invite") => {
            let resp = handle_api_social_accept_received_invite(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/dismiss-received-invite") => {
            let resp = handle_api_social_dismiss_received_invite(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/block") => {
            let resp = handle_api_social_block(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/mute") => {
            let resp = handle_api_social_mute(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/avatar-override") => {
            let resp = handle_api_social_avatar_override(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/trust") => {
            let resp = handle_api_social_trust(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("GET", "/api/safety/peers") => {
            let resp = handle_api_safety_peers(&state);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/safety/report") => {
            let resp = handle_api_safety_report(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/vault/export") => {
            let resp = handle_api_social_vault_export(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("POST", "/api/social/vault/import") => {
            let resp = handle_api_social_vault_import(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp);
        }
        ("GET", "/api/directory") => {
            let resp = handle_api_directory(&state, &query_params);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("GET", "/api/directory/feeds") => {
            let resp = handle_api_directory_feeds_list(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("POST", "/api/directory/feeds") => {
            let resp = handle_api_directory_feeds_post(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_string());
        }
        ("GET", "/api/directory/tile") => match handle_api_directory_tile(&state, &query_params) {
            Ok(tile) => {
                send_http_bytes_with_headers(
                    &mut stream,
                    200,
                    &tile.content_type,
                    &[("Cache-Control", "public, max-age=300")],
                    &tile.bytes,
                );
            }
            Err((status, msg)) => {
                let body = api_err(&msg).to_string();
                send_http(&mut stream, status, "application/json", &body);
            }
        },
        _ => send_http(&mut stream, 404, "text/plain", "Not Found"),
    }
}

fn build_join_client_args(
    ticket_str: &str,
    state_dir: &Path,
    profile: &PlayerProfile,
) -> Vec<String> {
    let profile_path = state_dir.join(PROFILE_JSON_FILE);
    let mut args = hosted_client_args(ticket_str);
    args.extend([
        "--profile-path".to_string(),
        profile_path.to_string_lossy().into_owned(),
        "--display-name".to_string(),
        profile.display_name.clone(),
        "--avatar-preset".to_string(),
        profile.default_avatar_preset_idx.to_string(),
    ]);
    args
}

fn handle_api_profile(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };

    let (updated_profile, social, runtime) = {
        let mut guard = state.lock().unwrap();
        let mut next = guard.profile.clone();

        if let Some(raw_name) = val.get("display_name") {
            let Some(name_str) = raw_name.as_str() else {
                return api_err("Display name must be a string.");
            };
            let cleaned: String = name_str
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .trim()
                .to_string();
            if cleaned.is_empty() {
                return api_err("Display name must not be empty.");
            }
            if cleaned.chars().count() > MAX_SOCIAL_NAME_LEN {
                return api_err(&format!(
                    "Display name must be at most {MAX_SOCIAL_NAME_LEN} characters."
                ));
            }
            next.display_name = sanitize_profile_text(&cleaned, MAX_SOCIAL_NAME_LEN);
        }

        if let Some(raw_bio) = val.get("bio") {
            let Some(bio_str) = raw_bio.as_str() else {
                return api_err("Bio must be a string.");
            };
            let cleaned: String = bio_str
                .chars()
                .filter(|c| !c.is_control())
                .collect::<String>()
                .trim()
                .to_string();
            if cleaned.chars().count() > MAX_PROFILE_BIO_LEN {
                return api_err(&format!(
                    "Bio must be at most {MAX_PROFILE_BIO_LEN} characters."
                ));
            }
            next.bio = sanitize_profile_text(&cleaned, MAX_PROFILE_BIO_LEN);
        }

        if let Some(raw_preset) = val.get("default_avatar_preset_idx") {
            let Some(idx_u64) = raw_preset.as_u64() else {
                return api_err("Default avatar preset must be a non-negative integer.");
            };
            let idx = idx_u64 as usize;
            if idx > MAX_AVATAR_PRESET_IDX {
                return api_err(&format!(
                    "Default avatar preset must be between 0 and {MAX_AVATAR_PRESET_IDX}."
                ));
            }
            next.default_avatar_preset_idx = idx;
        }

        if let Err(e) = next.save_to_dir(&guard.state_dir) {
            return api_err(&format!("Could not save profile: {e}"));
        }

        guard.display_name = next.display_name.clone();
        guard.identity.display_name = next.display_name.clone();
        guard.identity.profile = next.clone();
        guard.profile = next.clone();

        (next, Arc::clone(&guard.social), Arc::clone(&guard.runtime))
    };

    runtime.block_on(social.update_profile(&updated_profile.display_name));

    json!({
        "ok": true,
        "profile": {
            "display_name": updated_profile.display_name,
            "bio": updated_profile.bio,
            "default_avatar_preset_idx": updated_profile.default_avatar_preset_idx,
        }
    })
}

fn handle_api_host(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let name = val.get("world_name").and_then(Value::as_str).unwrap_or("");
    let manifold = val
        .get("manifold")
        .and_then(Value::as_str)
        .and_then(ManifoldKind::from_str_loose)
        .unwrap_or(ManifoldKind::Sphere);
    let radius = val
        .get("radius")
        .and_then(Value::as_f64)
        .unwrap_or(DEFAULT_WORLD_RADIUS_METERS);
    let privacy =
        match val.get("privacy").and_then(Value::as_str) {
            Some(raw) if !raw.trim().is_empty() => match InstancePrivacy::from_str_loose(raw) {
                Some(p) => p,
                None => return api_err(
                    "Invalid privacy mode. Expected public, friends_plus, friends, or invite_only.",
                ),
            },
            _ => InstancePrivacy::InviteOnly,
        };
    let max_peers = match val.get("max_peers") {
        Some(v) => match v.as_u64() {
            Some(n) => n as usize,
            None => {
                return api_err("Invalid max_peers value. Expected an integer between 1 and 64.")
            }
        },
        None => MAX_PEERS,
    };

    let (cfg, secret_key, owner_id, state_dir, local_only, runtime, social) = {
        let mut guard = state.lock().unwrap();
        let owner_pubkey = guard.signing_key.verifying_key().to_bytes();
        let cfg = match WorldConfig::new_random(name, manifold, radius, owner_pubkey)
            .and_then(|c| c.with_access(privacy, max_peers))
        {
            Ok(c) => c,
            Err(e) => return api_err(&e.to_string()),
        };
        guard.clear_session();
        (
            cfg,
            guard.identity.secret_key(),
            guard.identity.id(),
            guard.state_dir.clone(),
            guard.local_social,
            Arc::clone(&guard.runtime),
            Arc::clone(&guard.social),
        )
    };

    let endpoint = match runtime.block_on(bind_iroh_host_endpoint(secret_key, local_only)) {
        Ok(ep) => ep,
        Err(e) => return api_err(&format!("Could not start your world: {e}")),
    };
    let loro_manifold = match cfg.manifold {
        ManifoldKind::Sphere => Manifold::Sphere,
        ManifoldKind::Ring => Manifold::Ring,
        ManifoldKind::Flat => Manifold::Flat,
    };
    let planet_params = PlanetParams {
        seed: cfg.world_seed,
        gen_version: cfg.gen_version,
        radius: cfg.radius,
    };
    let world_doc = Arc::new(tokio::sync::Mutex::new(LoroWorldDoc::new(
        planet_params,
        loro_manifold,
        &cfg.world_name,
        &owner_id,
    )));
    let social_for_policy = Arc::clone(&social);
    let admission_policy = HostAdmissionPolicy::new(cfg.privacy, cfg.max_peers)
        .with_locked(cfg.locked)
        .with_safety(Arc::clone(social.safety()))
        .with_friend_checker(Arc::new(move |ep| social_for_policy.is_mutual_friend(ep)));
    let (host_session, persister) = runtime.block_on(async {
        let persister = HostedWorldPersister::spawn(state_dir, Arc::clone(&world_doc));
        let on_change = persister.on_change_callback();
        let host_session = HostSession::start_with_policy(
            endpoint,
            Arc::clone(&world_doc),
            admission_policy,
            Some(on_change),
        );
        host_session.set_topic_id(Some(cfg.topic_id));
        (host_session, persister)
    });
    let ticket = host_session.ticket();

    let (resp, host_for_social) = {
        let mut guard = state.lock().unwrap();
        let host = match WorldHost::from_iroh_ticket_with_state_dir(
            guard.signing_key.clone(),
            cfg.clone(),
            ticket,
            &guard.state_dir,
        ) {
            Ok(h) => Arc::new(h),
            Err(e) => {
                drop(guard);
                runtime.block_on(host_session.shutdown());
                let _ = runtime.block_on(persister.flush());
                return api_err(&format!("Could not start world host: {e}"));
            }
        };
        let invite = host.create_invite(None);
        let https_url = invite.to_https_url(&guard.https_fallback_base);
        let custom_uri = invite.to_custom_uri();
        let raw_ticket = invite.ticket.clone();

        let mut client_args = build_join_client_args(&raw_ticket, &guard.state_dir, &guard.profile);
        guard.append_client_safety_args(&mut client_args);
        let mut client = ManagedClient::spawn(
            guard.client_bin.as_deref(),
            guard.launch_client,
            &client_args,
        );
        let client_status = client.poll_status();

        let _ = guard.history.record_visit(SavedWorldEntry {
            id: format!("{}:{}", cfg.owner_fingerprint(), cfg.world_seed),
            world_name: cfg.world_name.clone(),
            manifold: cfg.manifold,
            radius: cfg.radius,
            world_seed: cfg.world_seed,
            topic_fingerprint: cfg.topic_fingerprint(),
            host_fingerprint: cfg.owner_fingerprint(),
            invite_uri: custom_uri.clone(),
            last_visited: 0,
            bookmarked: false,
            is_hosted_by_me: true,
        });

        let host_for_social = Arc::clone(&host);
        guard.session = Some(ActiveSession::Hosting {
            host,
            host_session: Some(host_session),
            persister: Some(persister),
            invite: Box::new(invite),
            client,
        });

        let resp = json!({
            "ok": true,
            "world": cfg.to_json(),
            "client_status": client_status,
            "invite": {
                "custom_uri": custom_uri,
                "https_url": https_url,
                "raw_ticket": raw_ticket,
            },
        });
        (resp, host_for_social)
    };

    runtime.block_on(social.set_hosted_world(Some(host_for_social)));
    resp
}

fn handle_api_preview(body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let input = val.get("input").and_then(Value::as_str).unwrap_or("");
    match parse_join_input(input) {
        Ok(JoinInput::Invite(invite)) => json!({
            "ok": true,
            "kind": "invite",
            "preview": invite.to_preview_json(),
        }),
        Ok(JoinInput::LegacyInvite(legacy)) => json!({
            "ok": true,
            "kind": "legacy_invite",
            "preview": legacy.to_preview_json(),
        }),
        Ok(JoinInput::RawTicket(ticket)) => json!({
            "ok": true,
            "kind": "raw_ticket",
            "host_fingerprint": hex::encode(&ticket.node_id[..8]),
            "addrs": ticket.addrs,
        }),
        Err(e) => api_err(&e.to_string()),
    }
}

fn handle_api_join(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let input = val.get("input").and_then(Value::as_str).unwrap_or("");
    let default_name = state.lock().unwrap().display_name.clone();
    let guest_name = val
        .get("guest_name")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&default_name);

    let meta = JoinDisplayMetadata {
        world_name: val
            .get("world_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from),
        manifold: val
            .get("manifold")
            .and_then(Value::as_str)
            .and_then(ManifoldKind::from_str_loose),
        radius: val.get("radius").and_then(Value::as_f64),
        world_seed: val.get("world_seed").and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        }),
    };

    perform_join_with_metadata(state, input, guest_name, Some(&meta))
}

struct JoinDisplayMetadata {
    world_name: Option<String>,
    manifold: Option<ManifoldKind>,
    radius: Option<f64>,
    world_seed: Option<u64>,
}

fn perform_join(state: &Arc<Mutex<LobbyState>>, input: &str, guest_name: &str) -> Value {
    perform_join_with_metadata(state, input, guest_name, None)
}

fn perform_join_with_metadata(
    state: &Arc<Mutex<LobbyState>>,
    input: &str,
    guest_name: &str,
    meta: Option<&JoinDisplayMetadata>,
) -> Value {
    let parsed = match parse_join_input(input) {
        Ok(p) => p,
        Err(e) => return api_err(&e.to_string()),
    };

    let (doc, ticket_str) = match parsed {
        JoinInput::Invite(invite) => {
            if invite.ticket.starts_with(RAW_TICKET_PREFIX) {
                match join_world_from_input(input, guest_name) {
                    Ok(synced) => (synced, invite.ticket.clone()),
                    Err(e) => return api_err(&e.to_string()),
                }
            } else {
                let cfg = WorldConfig {
                    world_name: invite.world_name.clone(),
                    manifold: invite.manifold,
                    radius: invite.radius,
                    world_seed: invite.world_seed,
                    gen_version: invite.version,
                    topic_id: invite.topic_id,
                    owner_pubkey: invite.host_pubkey,
                    locked: false,
                    privacy: InstancePrivacy::InviteOnly,
                    max_peers: MAX_PEERS,
                };
                (WorldDoc::new(cfg), invite.ticket.clone())
            }
        }
        JoinInput::LegacyInvite(legacy) => {
            if legacy.ticket.starts_with(RAW_TICKET_PREFIX) {
                match join_world_from_input(input, guest_name) {
                    Ok(synced) => (synced, legacy.ticket.clone()),
                    Err(e) => return api_err(&e.to_string()),
                }
            } else {
                let owner_pubkey =
                    worlds_core::signed_invite::EndpointTicket::decode(&legacy.ticket)
                        .map(|t| t.node_id)
                        .unwrap_or([0u8; 32]);
                let cfg = WorldConfig {
                    world_name: legacy.world_name.clone(),
                    manifold: legacy.manifold,
                    radius: legacy.radius,
                    world_seed: 0,
                    gen_version: 1,
                    topic_id: [0u8; 32],
                    owner_pubkey,
                    locked: false,
                    privacy: InstancePrivacy::InviteOnly,
                    max_peers: MAX_PEERS,
                };
                (WorldDoc::new(cfg), legacy.ticket.clone())
            }
        }
        JoinInput::RawTicket(ticket) => {
            let trimmed = input.trim().to_string();
            if trimmed.starts_with(RAW_TICKET_PREFIX) {
                match join_world_from_input(&trimmed, guest_name) {
                    Ok(synced) => (synced, trimmed),
                    Err(e) => return api_err(&e.to_string()),
                }
            } else {
                let cfg = WorldConfig {
                    world_name: meta
                        .and_then(|m| m.world_name.clone())
                        .unwrap_or_else(|| "Friend's World".to_string()),
                    manifold: meta
                        .and_then(|m| m.manifold)
                        .unwrap_or(ManifoldKind::Sphere),
                    radius: meta
                        .and_then(|m| m.radius)
                        .unwrap_or(DEFAULT_WORLD_RADIUS_METERS),
                    world_seed: meta.and_then(|m| m.world_seed).unwrap_or(0),
                    gen_version: 1,
                    topic_id: [0u8; 32],
                    owner_pubkey: ticket.node_id,
                    locked: false,
                    privacy: InstancePrivacy::InviteOnly,
                    max_peers: MAX_PEERS,
                };
                (WorldDoc::new(cfg), trimmed)
            }
        }
    };

    let cfg = doc.config.clone();
    let (client_status, social, rt) = {
        let mut guard = state.lock().unwrap();
        guard.clear_session();

        let mut client_args = build_join_client_args(&ticket_str, &guard.state_dir, &guard.profile);
        guard.append_client_safety_args(&mut client_args);
        let mut client = ManagedClient::spawn(
            guard.client_bin.as_deref(),
            guard.launch_client,
            &client_args,
        );
        let client_status = client.poll_status();

        let _ = guard.history.record_visit(SavedWorldEntry {
            id: format!("{}:{}", cfg.owner_fingerprint(), cfg.world_seed),
            world_name: cfg.world_name.clone(),
            manifold: cfg.manifold,
            radius: cfg.radius,
            world_seed: cfg.world_seed,
            topic_fingerprint: cfg.topic_fingerprint(),
            host_fingerprint: cfg.owner_fingerprint(),
            invite_uri: input.trim().to_string(),
            last_visited: 0,
            bookmarked: false,
            is_hosted_by_me: false,
        });
        guard.session = Some(ActiveSession::Joined {
            doc,
            invite_uri: input.trim().to_string(),
            client,
        });
        (
            client_status,
            Arc::clone(&guard.social),
            Arc::clone(&guard.runtime),
        )
    };
    rt.block_on(social.set_hosted_world(None));

    json!({
        "ok": true,
        "world": cfg.to_json(),
        "client_status": client_status,
    })
}

fn handle_api_rotate_topic(state: &Arc<Mutex<LobbyState>>) -> Value {
    let (resp, social, rt) = {
        let mut guard = state.lock().unwrap();
        let fallback_base = guard.https_fallback_base.clone();
        let runtime = Arc::clone(&guard.runtime);
        if let Some(ActiveSession::Hosting {
            host,
            host_session,
            invite,
            ..
        }) = &mut guard.session
        {
            let Some(hs) = host_session.as_ref() else {
                return api_err("Live host session is not active.");
            };
            let next_topic = host.rotate_topic();
            hs.rotate_topic(next_topic);
            runtime.block_on(hs.clear_invited_peers());
            let next_invite = host.create_invite(None);
            let cfg = host.current_config();
            let custom_uri = next_invite.to_custom_uri();
            let https_url = next_invite.to_https_url(&fallback_base);
            **invite = next_invite;
            let _ = guard.history.record_visit(SavedWorldEntry {
                id: format!("{}:{}", cfg.owner_fingerprint(), cfg.world_seed),
                world_name: cfg.world_name.clone(),
                manifold: cfg.manifold,
                radius: cfg.radius,
                world_seed: cfg.world_seed,
                topic_fingerprint: cfg.topic_fingerprint(),
                host_fingerprint: cfg.owner_fingerprint(),
                invite_uri: custom_uri.clone(),
                last_visited: 0,
                bookmarked: false,
                is_hosted_by_me: true,
            });
            (
                json!({
                    "ok": true,
                    "topic_fingerprint": cfg.topic_fingerprint(),
                    "https_url": https_url,
                    "custom_uri": custom_uri,
                }),
                Some(Arc::clone(&guard.social)),
                Some(runtime),
            )
        } else {
            (api_err("No hosted world is active."), None, None)
        }
    };
    if let (Some(social), Some(rt)) = (social, rt) {
        rt.block_on(social.broadcast_presence());
    }
    resp
}

fn handle_api_lock(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let locked = val.get("locked").and_then(Value::as_bool).unwrap_or(true);
    let (resp, social, rt) = {
        let mut guard = state.lock().unwrap();
        if let Some(ActiveSession::Hosting {
            host, host_session, ..
        }) = &mut guard.session
        {
            let Some(hs) = host_session.as_ref() else {
                return api_err("Live host session is not active.");
            };
            hs.set_locked(locked);
            host.set_locked(locked);
            (
                json!({
                    "ok": true,
                    "locked": locked,
                }),
                Some(Arc::clone(&guard.social)),
                Some(Arc::clone(&guard.runtime)),
            )
        } else {
            (api_err("No hosted world is active."), None, None)
        }
    };
    if let (Some(social), Some(rt)) = (social, rt) {
        rt.block_on(social.broadcast_presence());
    }
    resp
}

fn parse_peer_endpoint_id(raw: &str) -> Result<EndpointId, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Missing peer endpoint_id.".to_string());
    }
    if let Ok(ep) = trimmed.parse::<EndpointId>() {
        return Ok(ep);
    }
    if let Ok(ep) = parse_ed25519_key(trimmed) {
        return Ok(ep);
    }
    if let Ok(pk) = decode_did_key(trimmed) {
        if let Ok(ep) = EndpointId::from_bytes(&pk) {
            return Ok(ep);
        }
    }
    Err(format!("Invalid peer identifier '{trimmed}'."))
}

fn handle_api_privacy(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let Some(raw_privacy) = val.get("privacy").and_then(Value::as_str) else {
        return api_err("Missing privacy field.");
    };
    let Some(privacy) = InstancePrivacy::from_str_loose(raw_privacy) else {
        return api_err(
            "Invalid privacy mode. Expected public, friends_plus, friends, or invite_only.",
        );
    };
    let (resp, social, rt) = {
        let mut guard = state.lock().unwrap();
        let runtime = Arc::clone(&guard.runtime);
        if let Some(ActiveSession::Hosting {
            host, host_session, ..
        }) = &mut guard.session
        {
            host.set_privacy(privacy);
            if let Some(hs) = host_session.as_ref() {
                runtime.block_on(hs.set_privacy(privacy));
            }
            (
                json!({
                    "ok": true,
                    "privacy": privacy.as_str(),
                }),
                Some(Arc::clone(&guard.social)),
                Some(runtime),
            )
        } else {
            (api_err("No hosted world is active."), None, None)
        }
    };
    if let (Some(social), Some(rt)) = (social, rt) {
        rt.block_on(social.broadcast_presence());
    }
    resp
}

fn handle_api_moderation_kick(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let raw_peer = val
        .get("endpoint_id")
        .or_else(|| val.get("peer_id"))
        .or_else(|| val.get("peer_did"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let peer_id = match parse_peer_endpoint_id(raw_peer) {
        Ok(ep) => ep,
        Err(e) => return api_err(&e),
    };
    let guard = state.lock().unwrap();
    let runtime = Arc::clone(&guard.runtime);
    if let Some(ActiveSession::Hosting {
        host_session: Some(hs),
        ..
    }) = &guard.session
    {
        match runtime.block_on(hs.kick_peer(peer_id)) {
            Ok(kicked) => json!({
                "ok": true,
                "kicked": kicked,
                "endpoint_id": peer_id.to_string(),
            }),
            Err(e) => api_err(&e.to_string()),
        }
    } else {
        api_err("No active hosted world session.")
    }
}

fn handle_api_moderation_ban(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let raw_peer = val
        .get("endpoint_id")
        .or_else(|| val.get("peer_id"))
        .or_else(|| val.get("peer_did"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let peer_id = match parse_peer_endpoint_id(raw_peer) {
        Ok(ep) => ep,
        Err(e) => return api_err(&e),
    };
    let banned = val.get("banned").and_then(Value::as_bool).unwrap_or(true);
    let guard = state.lock().unwrap();
    let runtime = Arc::clone(&guard.runtime);
    if let Some(ActiveSession::Hosting {
        host_session: Some(hs),
        ..
    }) = &guard.session
    {
        if banned {
            match runtime.block_on(hs.ban_peer(peer_id)) {
                Ok(disconnected) => json!({
                    "ok": true,
                    "banned": true,
                    "disconnected": disconnected,
                    "endpoint_id": peer_id.to_string(),
                }),
                Err(e) => api_err(&e.to_string()),
            }
        } else {
            let unbanned = runtime.block_on(hs.unban_peer(peer_id));
            json!({
                "ok": true,
                "banned": false,
                "unbanned": unbanned,
                "endpoint_id": peer_id.to_string(),
            })
        }
    } else {
        api_err("No active hosted world session.")
    }
}

fn handle_api_bookmark(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let id = val.get("id").and_then(Value::as_str).unwrap_or("");
    let bookmarked = val
        .get("bookmarked")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let mut guard = state.lock().unwrap();
    match guard.history.set_bookmarked(id, bookmarked) {
        Ok(found) => json!({ "ok": found }),
        Err(e) => api_err(&e.to_string()),
    }
}

fn handle_api_ipc_confirm(state: &Arc<Mutex<LobbyState>>) -> Value {
    let (raw_uri, guest_name) = {
        let mut guard = state.lock().unwrap();
        let name = guard.display_name.clone();
        match guard.pending_deep_link.take() {
            Some(p) => (p.raw_uri, name),
            None => return api_err("No pending invite link to confirm."),
        }
    };
    perform_join(state, &raw_uri, &guest_name)
}

fn social_handles(
    state: &Arc<Mutex<LobbyState>>,
) -> (Arc<SocialNode>, Arc<tokio::runtime::Runtime>, String) {
    let guard = state.lock().unwrap();
    (
        Arc::clone(&guard.social),
        Arc::clone(&guard.runtime),
        guard.display_name.clone(),
    )
}

fn json_ok(val: serde_json::Value) -> String {
    serde_json::to_string(&val).unwrap_or_else(|_| r#"{"ok":true}"#.into())
}

fn json_err(msg: &str) -> String {
    serde_json::json!({ "ok": false, "error": msg }).to_string()
}

fn handle_api_social_status(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let Some(status_str) = val.get("status").and_then(|v| v.as_str()) else {
        return json_err("Missing status");
    };
    let Some(status) = PresenceStatus::from_str_loose(status_str) else {
        return json_err("Unknown presence status");
    };
    let (social, rt, _) = social_handles(state);
    let delivered = rt.block_on(social.set_status(status));
    json_ok(serde_json::json!({
        "ok": true,
        "status": status.as_str(),
        "beacons_delivered": delivered
    }))
}

fn handle_api_social_friend_request(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let input = val.get("input").and_then(|v| v.as_str()).unwrap_or("");
    let note = val.get("note").and_then(|v| v.as_str()).map(String::from);
    let (social, rt, _) = social_handles(state);
    match rt.block_on(social.send_friend_request(input, note)) {
        Ok(pending) => json_ok(serde_json::json!({ "ok": true, "pending": pending })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_friend_accept(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let trust_peer = val
        .get("trust_peer")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let (social, rt, _) = social_handles(state);
    match rt.block_on(social.accept_friend_request(peer_did, trust_peer)) {
        Ok(friend) => json_ok(serde_json::json!({ "ok": true, "friend": friend })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_friend_reject(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let reason = val.get("reason").and_then(|v| v.as_str()).map(String::from);
    let (social, rt, _) = social_handles(state);
    match rt.block_on(social.reject_friend_request(peer_did, reason)) {
        Ok(()) => json_ok(serde_json::json!({ "ok": true })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_friend_remove(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let (social, rt, _) = social_handles(state);
    match rt.block_on(social.remove_friend(peer_did)) {
        Ok(removed) => json_ok(serde_json::json!({ "ok": true, "removed": removed })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_join_friend(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let (social, rt, display_name) = social_handles(state);
    match rt.block_on(social.join_friend(peer_did)) {
        Ok(invite) => {
            let uri = invite.to_custom_uri();
            perform_join(state, &uri, &display_name).to_string()
        }
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_request_invite(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let message = val
        .get("message")
        .and_then(|v| v.as_str())
        .map(String::from);
    let (social, rt, _) = social_handles(state);
    match rt.block_on(social.request_invite(peer_did, message)) {
        Ok(request_id) => json_ok(serde_json::json!({ "ok": true, "request_id": request_id })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_invite_respond(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let request_id = val.get("request_id").and_then(|v| v.as_str()).unwrap_or("");
    let approve = val
        .get("approve")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let (social, rt, _) = social_handles(state);
    let requester_did = if approve {
        social
            .snapshot()
            .pending_invite_requests
            .into_iter()
            .find(|r| r.request_id == request_id)
            .map(|r| r.peer_did)
    } else {
        None
    };
    match rt.block_on(social.respond_invite_request(request_id, approve)) {
        Ok(_) => {
            if approve {
                if let Some(did) = requester_did {
                    if let Ok(peer_ep) = parse_peer_endpoint_id(&did) {
                        let guard = state.lock().unwrap();
                        if let Some(ActiveSession::Hosting {
                            host_session: Some(hs),
                            ..
                        }) = &guard.session
                        {
                            rt.block_on(hs.allow_invited_peer(peer_ep));
                        }
                    }
                }
            }
            json_ok(serde_json::json!({ "ok": true, "approved": approve }))
        }
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_accept_received_invite(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let request_id = val.get("request_id").and_then(|v| v.as_str()).unwrap_or("");
    let (social, _, display_name) = social_handles(state);
    let Some(received) = social.peek_received_invite(request_id) else {
        return json_err("Approved invite not found.");
    };
    let result = perform_join(state, &received.invite_uri, &display_name);
    if result.get("ok").and_then(Value::as_bool) == Some(true) {
        let _ = social.take_received_invite(request_id);
    }
    result.to_string()
}

fn handle_api_social_dismiss_received_invite(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let request_id = val.get("request_id").and_then(|v| v.as_str()).unwrap_or("");
    let (social, _, _) = social_handles(state);
    let dismissed = social.dismiss_received_invite(request_id);
    json_ok(serde_json::json!({ "ok": dismissed }))
}

fn parse_peer_key(raw: &str) -> Result<iroh::EndpointId, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Missing peer key (expected did:key:z..., ed25519:..., or EndpointId).".into());
    }
    if let Ok(ep) = parse_ed25519_key(trimmed) {
        return Ok(ep);
    }
    if let Ok(pk) = decode_did_key(trimmed) {
        return iroh::EndpointId::from_bytes(&pk)
            .map_err(|e| format!("Invalid Ed25519 key in DID: {e}"));
    }
    trimmed.parse::<iroh::EndpointId>().map_err(|_| {
        format!("Invalid peer key '{trimmed}' (expected did:key:z..., ed25519:..., or EndpointId)")
    })
}

fn extract_peer_key_field(val: &Value) -> &str {
    val.get("peer_key")
        .or_else(|| val.get("peer_did"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
}

fn avatar_override_to_wire(ov: Option<AvatarOverride>) -> Value {
    match ov {
        Some(AvatarOverride::ShowGltf) => Value::String("show_gltf".into()),
        Some(AvatarOverride::ForceCapsule) => Value::String("force_capsule".into()),
        None => Value::Null,
    }
}

fn render_mode_to_wire(mode: AvatarRenderMode) -> &'static str {
    match mode {
        AvatarRenderMode::Hidden => "hidden",
        AvatarRenderMode::SafeCapsule => "safe_capsule",
        AvatarRenderMode::GltfAvatar => "gltf_avatar",
    }
}

fn parse_report_target_type(raw: &str) -> Result<ReportTargetType, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "peer" => Ok(ReportTargetType::Peer),
        "world" => Ok(ReportTargetType::World),
        other => Err(format!(
            "Invalid target_type '{other}' (expected 'peer' or 'world')"
        )),
    }
}

fn parse_report_category(raw: &str) -> Result<ReportCategory, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "harassment" => Ok(ReportCategory::Harassment),
        "misrated_content" => Ok(ReportCategory::MisratedContent),
        "malicious_asset" => Ok(ReportCategory::MaliciousAsset),
        "spam" => Ok(ReportCategory::Spam),
        "other" => Ok(ReportCategory::Other),
        other => Err(format!(
            "Invalid category '{other}' (expected harassment, misrated_content, malicious_asset, spam, or other)"
        )),
    }
}

fn now_utc_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1)
}

fn handle_api_social_block(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_input = extract_peer_key_field(&val);
    let blocked = val.get("blocked").and_then(|v| v.as_bool()).unwrap_or(true);
    let peer_ep = match parse_peer_key(peer_input) {
        Ok(ep) => ep,
        Err(e) => return json_err(&e),
    };
    let (social, rt, local_ep, safety_path) = {
        let guard = state.lock().unwrap();
        (
            Arc::clone(&guard.social),
            Arc::clone(&guard.runtime),
            guard.identity.secret_key().public(),
            guard.safety_path.clone(),
        )
    };
    if blocked && peer_ep == local_ep {
        return json_err("Cannot block your own player identity key.");
    }
    let canonical_did = encode_did_key(peer_ep.as_bytes());
    let res = if blocked {
        social.block_peer(&canonical_did)
    } else {
        social.unblock_peer(&canonical_did)
    };
    if let Err(e) = res {
        return json_err(&e.to_string());
    }
    if let Err(e) = social.safety().save_to_federated_vault(&safety_path) {
        return json_err(&format!("Failed to persist safety vault: {e}"));
    }
    if blocked {
        let guard = state.lock().unwrap();
        if let Some(ActiveSession::Hosting {
            host_session: Some(hs),
            ..
        }) = &guard.session
        {
            let _ = rt.block_on(hs.kick_peer(peer_ep));
        }
    }
    json_ok(serde_json::json!({
        "ok": true,
        "peer_key": format_ed25519_key(peer_ep),
        "peer_did": canonical_did,
        "blocked": blocked
    }))
}

fn handle_api_social_mute(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_input = extract_peer_key_field(&val);
    let muted = val.get("muted").and_then(|v| v.as_bool()).unwrap_or(true);
    let peer_ep = match parse_peer_key(peer_input) {
        Ok(ep) => ep,
        Err(e) => return json_err(&e),
    };
    let (social, safety_path) = {
        let guard = state.lock().unwrap();
        (Arc::clone(&guard.social), guard.safety_path.clone())
    };
    let safety = social.safety();
    if muted {
        safety.mute_peer(peer_ep);
    } else {
        safety.unmute_peer(peer_ep);
    }
    if let Err(e) = safety.save_to_federated_vault(&safety_path) {
        return json_err(&format!("Failed to persist safety vault: {e}"));
    }
    json_ok(serde_json::json!({
        "ok": true,
        "peer_key": format_ed25519_key(peer_ep),
        "peer_did": encode_did_key(peer_ep.as_bytes()),
        "muted": muted
    }))
}

fn handle_api_social_avatar_override(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_input = extract_peer_key_field(&val);
    let peer_ep = match parse_peer_key(peer_input) {
        Ok(ep) => ep,
        Err(e) => return json_err(&e),
    };
    let override_val = match val.get("override") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "" | "default" | "none" => None,
            "show_gltf" => Some(AvatarOverride::ShowGltf),
            "force_capsule" => Some(AvatarOverride::ForceCapsule),
            other => {
                return json_err(&format!(
                    "Invalid avatar override '{other}' (expected 'show_gltf', 'force_capsule', or 'default')"
                ));
            }
        },
        _ => return json_err("Field 'override' must be a string or null."),
    };

    let (social, safety_path) = {
        let guard = state.lock().unwrap();
        (Arc::clone(&guard.social), guard.safety_path.clone())
    };
    let safety = social.safety();
    safety.set_avatar_override(peer_ep, override_val);
    if let Err(e) = safety.save_to_federated_vault(&safety_path) {
        return json_err(&format!("Failed to persist safety vault: {e}"));
    }
    json_ok(serde_json::json!({
        "ok": true,
        "peer_key": format_ed25519_key(peer_ep),
        "peer_did": encode_did_key(peer_ep.as_bytes()),
        "override": avatar_override_to_wire(override_val),
        "render_mode": render_mode_to_wire(safety.resolve_avatar_render_mode(peer_ep))
    }))
}

fn handle_api_safety_peers(state: &Arc<Mutex<LobbyState>>) -> String {
    let (social, report_endpoint_configured) = {
        let guard = state.lock().unwrap();
        (
            Arc::clone(&guard.social),
            guard
                .report_endpoint
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty()),
        )
    };
    let safety = social.safety();
    let snap = social.snapshot();

    let mut muted_keys: Vec<String> = safety
        .muted_peers()
        .into_iter()
        .map(format_ed25519_key)
        .collect();
    let mut blocked_keys: Vec<String> = safety
        .blocked_peers()
        .into_iter()
        .map(format_ed25519_key)
        .collect();
    let mut trusted_keys: Vec<String> = safety
        .trusted_peers()
        .into_iter()
        .map(format_ed25519_key)
        .collect();
    muted_keys.sort();
    blocked_keys.sort();
    trusted_keys.sort();

    let overrides_map = safety.avatar_overrides();
    let mut all_keys: BTreeSet<String> = BTreeSet::new();
    for k in &muted_keys {
        all_keys.insert(k.clone());
    }
    for k in &blocked_keys {
        all_keys.insert(k.clone());
    }
    for k in &trusted_keys {
        all_keys.insert(k.clone());
    }
    let mut overrides_json = serde_json::Map::new();
    for (ep, ov) in &overrides_map {
        let k = format_ed25519_key(*ep);
        all_keys.insert(k.clone());
        overrides_json.insert(k, avatar_override_to_wire(Some(*ov)));
    }

    let mut peers = Vec::with_capacity(all_keys.len());
    for peer_key in all_keys {
        let Ok(ep) = parse_ed25519_key(&peer_key) else {
            continue;
        };
        let peer_did = encode_did_key(ep.as_bytes());
        let friend = snap.friends.iter().find(|f| f.peer_did == peer_did);
        peers.push(json!({
            "peer_key": peer_key,
            "peer_did": peer_did,
            "display_name": friend.map(|f| f.display_name.clone()),
            "is_friend": friend.is_some(),
            "muted": safety.is_muted(ep),
            "blocked": safety.is_blocked(ep),
            "trusted": safety.is_trusted(ep),
            "avatar_override": avatar_override_to_wire(safety.avatar_override(ep)),
            "render_mode": render_mode_to_wire(safety.resolve_avatar_render_mode(ep)),
        }));
    }

    json_ok(json!({
        "ok": true,
        "safe_mode": safety.is_safe_mode(),
        "report_endpoint_configured": report_endpoint_configured,
        "muted_peers": muted_keys,
        "blocked_peers": blocked_keys,
        "trusted_peers": trusted_keys,
        "avatar_overrides": overrides_json,
        "peers": peers,
    }))
}

async fn deliver_lobby_report(
    endpoint: &str,
    report: &SignedAbuseReport,
    timeout: Duration,
) -> Result<u16, String> {
    report
        .verify()
        .map_err(|e| format!("Signed abuse report verification failed: {e}"))?;
    if let Some(rest) = endpoint.strip_prefix("http://") {
        let (authority, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        if let Ok(addr) = authority.parse::<SocketAddr>() {
            return deliver_report_http(addr, path, report, timeout)
                .await
                .map_err(|e| format!("Failed to deliver abuse report: {e}"));
        }
    }
    deliver_report_https(endpoint, report, timeout)
        .await
        .map_err(|e| format!("Failed to deliver abuse report: {e}"))
}

fn handle_api_safety_report(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let target_type_str = val
        .get("target_type")
        .and_then(|v| v.as_str())
        .unwrap_or("peer");
    let target_type = match parse_report_target_type(target_type_str) {
        Ok(t) => t,
        Err(e) => return json_err(&e),
    };
    let raw_target_id = val
        .get("target_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if raw_target_id.is_empty() {
        return json_err("Missing required 'target_id' field.");
    }
    let category_str = val
        .get("category")
        .and_then(|v| v.as_str())
        .unwrap_or("other");
    let category = match parse_report_category(category_str) {
        Ok(c) => c,
        Err(e) => return json_err(&e),
    };
    let notes = val
        .get("notes")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");

    let (secret_key, local_ep, report_endpoint, rt) = {
        let guard = state.lock().unwrap();
        let sk = guard.identity.secret_key();
        let ep = sk.public();
        (
            sk,
            ep,
            guard.report_endpoint.clone(),
            Arc::clone(&guard.runtime),
        )
    };

    let target_id = if target_type == ReportTargetType::Peer {
        match parse_peer_key(raw_target_id) {
            Ok(ep) => {
                if ep == local_ep {
                    return json_err("Cannot report your own player identity key.");
                }
                format_ed25519_key(ep)
            }
            Err(e) => return json_err(&e),
        }
    } else {
        raw_target_id.to_string()
    };

    let Some(endpoint) = report_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return json_err(NO_REPORT_ENDPOINT_ERROR);
    };

    let report = match SignedAbuseReport::sign(
        &secret_key,
        target_type,
        &target_id,
        category,
        notes,
        now_utc_ms(),
    ) {
        Ok(r) => r,
        Err(e) => return json_err(&format!("Failed to sign abuse report: {e}")),
    };
    if let Err(e) = report.verify() {
        return json_err(&format!("Signed abuse report verification failed: {e}"));
    }

    match rt.block_on(deliver_lobby_report(
        endpoint,
        &report,
        Duration::from_secs(10),
    )) {
        Ok(status) => json_ok(json!({
            "ok": true,
            "status": status,
            "reporter_key": report.reporter_key,
            "target_type": report.target_type.wire_name(),
            "target_id": report.target_id,
            "category": report.category.wire_name(),
        })),
        Err(e) => json_err(&e),
    }
}

fn handle_api_social_trust(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let trusted = val.get("trusted").and_then(|v| v.as_bool()).unwrap_or(true);
    let (social, _, _) = social_handles(state);
    match social.set_peer_trusted(peer_did, trusted) {
        Ok(()) => json_ok(serde_json::json!({ "ok": true, "trusted": trusted })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_vault_export(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let passphrase = val.get("passphrase").and_then(|v| v.as_str()).unwrap_or("");
    let (social, _, _) = social_handles(state);
    match social.export_vault_base64(passphrase) {
        Ok(vault_b64) => json_ok(serde_json::json!({ "ok": true, "vault_b64": vault_b64 })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_vault_import(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let vault_b64 = val.get("vault_b64").and_then(|v| v.as_str()).unwrap_or("");
    let passphrase = val.get("passphrase").and_then(|v| v.as_str()).unwrap_or("");
    let (social, _, _) = social_handles(state);
    match social.import_vault_base64(vault_b64, passphrase) {
        Ok(restored_count) => {
            json_ok(serde_json::json!({ "ok": true, "restored_count": restored_count }))
        }
        Err(e) => json_err(&e.to_string()),
    }
}

fn checkpoint_meta_to_json(meta: &CheckpointMeta) -> Value {
    json!({
        "name": meta.name,
        "created_at_unix_secs": meta.created_at_unix_secs,
        "acl_epoch": meta.acl_epoch,
        "snapshot_bytes_len": meta.snapshot_bytes_len,
        "automatic": meta.automatic,
    })
}

fn handle_api_checkpoints_list(state: &Arc<Mutex<LobbyState>>) -> Value {
    let host = {
        let guard = state.lock().unwrap();
        match &guard.session {
            Some(ActiveSession::Hosting { host, .. }) => Arc::clone(host),
            _ => return api_err("No hosted world is active."),
        }
    };
    let items: Vec<Value> = host
        .list_checkpoints()
        .iter()
        .map(checkpoint_meta_to_json)
        .collect();
    json!({
        "ok": true,
        "checkpoints": items,
    })
}

fn handle_api_checkpoints_save(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = if body.trim().is_empty() {
        json!({})
    } else {
        match serde_json::from_str(body) {
            Ok(v) => v,
            Err(e) => return api_err(&format!("Invalid JSON: {e}")),
        }
    };
    let name = val.get("name").and_then(Value::as_str);
    let automatic = val
        .get("automatic")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let (host, snapshot_bytes) = {
        let guard = state.lock().unwrap();
        match &guard.session {
            Some(ActiveSession::Hosting {
                host, host_session, ..
            }) => {
                let Some(hs) = host_session.as_ref() else {
                    return api_err("Live host session is not active.");
                };
                let snapshot_bytes = guard.runtime.block_on(hs.export_snapshot());
                (Arc::clone(host), snapshot_bytes)
            }
            _ => return api_err("No hosted world is active."),
        }
    };
    match host.save_checkpoint_bytes(name, automatic, snapshot_bytes) {
        Ok(meta) => json!({
            "ok": true,
            "checkpoint": checkpoint_meta_to_json(&meta),
        }),
        Err(e) => api_err(&e),
    }
}

fn handle_api_checkpoints_restore(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let Some(name) = val
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return api_err("Missing required 'name' field.");
    };
    let host = {
        let guard = state.lock().unwrap();
        match &guard.session {
            Some(ActiveSession::Hosting { host, .. }) => Arc::clone(host),
            _ => return api_err("No hosted world is active."),
        }
    };
    let (meta, snapshot_bytes, next_revision) = match host.get_checkpoint_bytes(name) {
        Ok(data) => data,
        Err(e) => return api_err(&e),
    };
    {
        let guard = state.lock().unwrap();
        let Some(ActiveSession::Hosting { host_session, .. }) = &guard.session else {
            return api_err("No hosted world is active.");
        };
        let Some(hs) = host_session.as_ref() else {
            return api_err("Live host session is not active.");
        };
        let host_secret = guard.identity.secret_key();
        if let Err(e) = guard.runtime.block_on(hs.restore_checkpoint(
            &host_secret,
            &snapshot_bytes,
            next_revision,
        )) {
            return api_err(&format!("Could not restore checkpoint: {e}"));
        }
    }
    let revision = host.record_checkpoint_restore_revision(next_revision);
    json!({
        "ok": true,
        "restored": checkpoint_meta_to_json(&meta),
        "world": host.current_config().to_json(),
        "revision": revision,
    })
}

fn handle_api_directory(
    state: &Arc<Mutex<LobbyState>>,
    query_params: &[(String, String)],
) -> Value {
    let query = parse_directory_query(query_params);
    // Snapshot state under a brief lock so network I/O never blocks /api/state.
    let (starter_feed, subscriptions, cached_feeds, safety, runtime) = {
        let guard = state.lock().unwrap();
        let (starter, subs, cache) = guard.directory.snapshot_for_fetch();
        (
            starter,
            subs,
            cache,
            Arc::clone(&guard.safety),
            Arc::clone(&guard.runtime),
        )
    };

    let (response, fresh_cache) = runtime.block_on(fetch_and_merge_directory(
        starter_feed,
        subscriptions,
        cached_feeds,
        &safety,
        query,
        default_directory_timeout(),
    ));

    if !fresh_cache.is_empty() {
        state.lock().unwrap().directory.update_cache(fresh_cache);
    }

    serde_json::to_value(response).unwrap_or_else(|e| api_err(&format!("Serialization error: {e}")))
}

fn handle_api_directory_feeds_list(state: &Arc<Mutex<LobbyState>>) -> Value {
    let guard = state.lock().unwrap();
    feeds_list_json(guard.directory.subscriptions())
}

fn handle_api_directory_feeds_post(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let action = val
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("add")
        .trim()
        .to_ascii_lowercase();
    let url = val.get("url").and_then(Value::as_str).unwrap_or("").trim();
    if url.is_empty() {
        return api_err("Missing required 'url' field.");
    }
    let name = val.get("name").and_then(Value::as_str);

    let mut guard = state.lock().unwrap();
    match action.as_str() {
        "remove" | "delete" | "unsubscribe" => match guard.directory.remove_feed(url) {
            Ok(removed) => json!({
                "ok": true,
                "removed": removed,
                "feeds": guard.directory.subscriptions(),
            }),
            Err(e) => api_err(&e),
        },
        "add" | "subscribe" => match guard.directory.add_feed(url, name) {
            Ok(feed) => json!({
                "ok": true,
                "feed": feed,
                "feeds": guard.directory.subscriptions(),
            }),
            Err(e) => api_err(&e),
        },
        other => api_err(&format!(
            "Unsupported action '{other}' (expected 'add' or 'remove')."
        )),
    }
}

fn handle_api_directory_tile(
    state: &Arc<Mutex<LobbyState>>,
    query_params: &[(String, String)],
) -> Result<directory::ProxiedTile, (u16, String)> {
    let raw_url = query_params
        .iter()
        .find(|(k, _)| k == "url")
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
        .trim();
    if raw_url.is_empty() {
        return Err((400, "Missing required 'url' query parameter.".to_string()));
    }
    let runtime = Arc::clone(&state.lock().unwrap().runtime);
    runtime.block_on(proxy_map_tile(
        raw_url,
        default_tile_max_bytes(),
        default_directory_timeout(),
    ))
}

fn api_err(message: &str) -> Value {
    json!({
        "ok": false,
        "error": message,
    })
}

const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

fn send_http(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    send_http_bytes_with_headers(stream, status, content_type, &[], body.as_bytes());
}

fn send_http_bytes_with_headers(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        502 => "Bad Gateway",
        504 => "Gateway Timeout",
        _ => "Error",
    };
    let mut header = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nContent-Security-Policy: {CONTENT_SECURITY_POLICY}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        header.push_str(&format!("{k}: {v}\r\n"));
    }
    header.push_str("\r\n");
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!(
            "worlds-lobby-test-{label}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn checkpoint_api_save_list_restore_and_host_only_guard() {
        let dir = unique_temp_dir("cp-api");
        let state = Arc::new(Mutex::new(
            LobbyState::new(
                dir.join("state"),
                None,
                dir.join("history.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state"),
        ));

        // Without an active hosted world, all checkpoint routes reject.
        assert_eq!(
            handle_api_checkpoints_list(&state)
                .get("ok")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            handle_api_checkpoints_save(&state, r#"{"name":"before"}"#)
                .get("ok")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            handle_api_checkpoints_restore(&state, r#"{"name":"before"}"#)
                .get("ok")
                .and_then(Value::as_bool),
            Some(false)
        );

        // Start a hosted world.
        let host_resp = handle_api_host(
            &state,
            r#"{"world_name":"Checkpoint Island","manifold":"sphere","radius":64}"#,
        );
        assert_eq!(host_resp.get("ok").and_then(Value::as_bool), Some(true));

        // Add an initial object to the live LoroWorldDoc and save a named checkpoint.
        {
            let guard = state.lock().unwrap();
            let owner_id = guard.identity.id();
            if let Some(ActiveSession::Hosting {
                host_session: Some(hs),
                ..
            }) = &guard.session
            {
                guard.runtime.block_on(async {
                    let mut w = hs.world().lock().await;
                    w.grant_editor("editor-alice");
                    w.spawn_object(
                        None,
                        "blake3:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                        [0.0, 65.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        [1.0, 1.0, 1.0],
                        &owner_id,
                    )
                    .unwrap();
                });
            }
        }
        let save_resp = handle_api_checkpoints_save(&state, r#"{"name":"before_grief"}"#);
        assert_eq!(save_resp.get("ok").and_then(Value::as_bool), Some(true));
        let snap_len = save_resp
            .get("checkpoint")
            .and_then(|c| c.get("snapshot_bytes_len"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        assert!(
            snap_len > 0,
            "saved LoroWorldDoc snapshot must be non-empty"
        );

        // List checkpoints shows our saved checkpoint.
        let list_resp = handle_api_checkpoints_list(&state);
        assert_eq!(list_resp.get("ok").and_then(Value::as_bool), Some(true));
        let list_json = list_resp.to_string();
        assert!(list_json.contains("before_grief"));

        // Mutate live LoroWorldDoc, revoke editor, and lock the world via API, then restore checkpoint.
        {
            let guard = state.lock().unwrap();
            let owner_id = guard.identity.id();
            if let Some(ActiveSession::Hosting {
                host_session: Some(hs),
                ..
            }) = &guard.session
            {
                guard.runtime.block_on(async {
                    let mut w = hs.world().lock().await;
                    w.spawn_object(
                        None,
                        "blake3:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
                        [4.0, 65.0, 0.0],
                        [0.0, 0.0, 0.0, 1.0],
                        [1.0, 1.0, 1.0],
                        &owner_id,
                    )
                    .unwrap();
                    w.revoke_editor("editor-alice");
                });
            }
        }
        let lock_resp = handle_api_lock(&state, r#"{"locked":true}"#);
        assert_eq!(lock_resp.get("ok").and_then(Value::as_bool), Some(true));

        let restore_resp = handle_api_checkpoints_restore(&state, r#"{"name":"before_grief"}"#);
        assert_eq!(restore_resp.get("ok").and_then(Value::as_bool), Some(true));

        // Live LoroWorldDoc reverted to 1 entity, editor revocation survived, and HostSession stayed locked.
        {
            let guard = state.lock().unwrap();
            if let Some(ActiveSession::Hosting {
                host,
                host_session: Some(hs),
                ..
            }) = &guard.session
            {
                let (entity_count, alice_can_write) = guard.runtime.block_on(async {
                    let w = hs.world().lock().await;
                    (w.scene_entity_count(), w.can_write("editor-alice"))
                });
                assert_eq!(entity_count, 1);
                assert!(
                    !alice_can_write,
                    "editor revocation must be preserved across checkpoint restore"
                );
                assert!(host.current_config().locked);
                assert!(hs.is_locked());
            } else {
                panic!("expected active hosting session");
            }
        }

        state.lock().unwrap().clear_session();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lobby_state_preserves_device_endpoint_and_root_did_across_restarts() {
        let state_dir = env::temp_dir().join(format!(
            "linkpoint-worlds-lobby-persist-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&state_dir);
        let history_path = state_dir.join("history.json");

        let first = LobbyState::new(
            state_dir.clone(),
            None,
            history_path.clone(),
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
            None,
            false,
            true,
        )
        .expect("create first lobby state");
        let first_root_did = first.root_did.clone();
        let first_endpoint = first.endpoint_id.clone();
        let first_pub = first.signing_key.verifying_key().to_bytes();
        assert!(first_root_did.starts_with("did:key:z6Mk"));
        drop(first);

        let second = LobbyState::new(
            state_dir.clone(),
            None,
            history_path,
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
            None,
            false,
            true,
        )
        .expect("create second lobby state");
        assert_eq!(second.root_did, first_root_did);
        assert_eq!(second.endpoint_id, first_endpoint);
        assert_eq!(second.signing_key.verifying_key().to_bytes(), first_pub);

        let _ = std::fs::remove_dir_all(&state_dir);
    }

    #[test]
    fn host_uses_join_client_args_and_forwards_lock_and_rotate_topic_to_host_session() {
        assert_eq!(
            hosted_client_args("endpoint_ticket_123"),
            vec!["join".to_string(), "endpoint_ticket_123".to_string()]
        );

        let dir = unique_temp_dir("access-forward");
        let state = Arc::new(Mutex::new(
            LobbyState::new(
                dir.join("state"),
                None,
                dir.join("history.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state"),
        ));

        let host_resp = handle_api_host(
            &state,
            r#"{"world_name":"Access Test","manifold":"sphere","radius":64}"#,
        );
        assert_eq!(host_resp.get("ok").and_then(Value::as_bool), Some(true));

        let initial_topic = {
            let guard = state.lock().unwrap();
            let Some(ActiveSession::Hosting {
                host, host_session, ..
            }) = &guard.session
            else {
                panic!("expected hosting session");
            };
            let cfg_topic = host.current_config().topic_id;
            assert_eq!(host_session.as_ref().unwrap().topic_id(), Some(cfg_topic));
            assert!(!host_session.as_ref().unwrap().is_locked());
            cfg_topic
        };

        let lock_resp = handle_api_lock(&state, r#"{"locked":true}"#);
        assert_eq!(lock_resp.get("ok").and_then(Value::as_bool), Some(true));
        {
            let guard = state.lock().unwrap();
            let Some(ActiveSession::Hosting {
                host, host_session, ..
            }) = &guard.session
            else {
                panic!("expected hosting session");
            };
            assert!(host.current_config().locked);
            assert!(host_session.as_ref().unwrap().is_locked());
        }

        let rotate_resp = handle_api_rotate_topic(&state);
        assert_eq!(rotate_resp.get("ok").and_then(Value::as_bool), Some(true));
        {
            let guard = state.lock().unwrap();
            let Some(ActiveSession::Hosting {
                host, host_session, ..
            }) = &guard.session
            else {
                panic!("expected hosting session");
            };
            let rotated_topic = host.current_config().topic_id;
            assert_ne!(rotated_topic, initial_topic);
            assert_eq!(
                host_session.as_ref().unwrap().topic_id(),
                Some(rotated_topic)
            );
        }

        state.lock().unwrap().clear_session();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_cli_accepts_deep_link_flag_and_positional_uri() {
        let with_flag = parse_cli_from(vec![
            "--deep-link".to_string(),
            "linkpoint://join#abc123".to_string(),
        ]);
        assert_eq!(
            with_flag.incoming_uri.as_deref(),
            Some("linkpoint://join#abc123")
        );

        let with_eq_flag = parse_cli_from(vec!["--deep-link=linkpoint://join#xyz789".to_string()]);
        assert_eq!(
            with_eq_flag.incoming_uri.as_deref(),
            Some("linkpoint://join#xyz789")
        );

        let positional = parse_cli_from(vec!["linkpoint://join#pos123".to_string()]);
        assert_eq!(
            positional.incoming_uri.as_deref(),
            Some("linkpoint://join#pos123")
        );

        // Default history_file must live inside the persistent state_dir, never env::temp_dir()
        assert!(positional.history_file.starts_with(&positional.state_dir));
        assert!(!positional.state_dir.starts_with(env::temp_dir()));
    }

    #[test]
    fn persistent_identity_and_history_survive_restart() {
        let dir = env::temp_dir().join(format!("lp_lobby_persist_test_{}", rand::random::<u64>()));
        let history_path = dir.join("linkpoint-worlds-history.json");

        let state1 = Arc::new(Mutex::new(
            LobbyState::new(
                dir.clone(),
                None,
                history_path.clone(),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state 1"),
        ));
        let fp1 = hex::encode(
            &state1
                .lock()
                .unwrap()
                .signing_key
                .verifying_key()
                .as_bytes()[..8],
        );

        let host_resp = handle_api_host(
            &state1,
            r#"{"world_name":"Persistent Haven","manifold":"sphere","radius":64}"#,
        );
        assert_eq!(host_resp.get("ok").and_then(Value::as_bool), Some(true));
        let custom_uri = host_resp
            .get("invite")
            .and_then(|i| i.get("custom_uri"))
            .and_then(Value::as_str)
            .expect("custom_uri");
        assert!(custom_uri.starts_with("linkpoint://join#"));
        let https_url = host_resp
            .get("invite")
            .and_then(|i| i.get("https_url"))
            .and_then(Value::as_str)
            .expect("https_url");
        assert!(https_url.starts_with("https://linkpoint.world/join#"));

        state1.lock().unwrap().clear_session();
        drop(state1);

        // Restart lobby against the same state_dir
        let state2 = LobbyState::new(
            dir.clone(),
            None,
            history_path,
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
            None,
            false,
            true,
        )
        .expect("reload lobby state 2");
        assert_eq!(
            hex::encode(&state2.signing_key.verifying_key().as_bytes()[..8]),
            fp1
        );
        assert_eq!(state2.history.entries().len(), 1);
        assert_eq!(state2.history.entries()[0].world_name, "Persistent Haven");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_deep_link_marks_valid_raw_ticket_without_preview_as_valid() {
        let dir = env::temp_dir().join(format!(
            "lp_lobby_raw_ticket_test_{}",
            rand::random::<u64>()
        ));
        let history_path = dir.join("linkpoint-worlds-history.json");
        let mut lobby = LobbyState::new(
            dir.clone(),
            None,
            history_path,
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
            None,
            false,
            true,
        )
        .expect("create lobby");

        let secret = iroh::SecretKey::generate();
        let ticket =
            iroh_tickets::endpoint::EndpointTicket::new(iroh::EndpointAddr::new(secret.public()))
                .to_string();
        lobby.queue_deep_link(ticket);

        let state_str = lobby.state_json_string();
        let json: Value = serde_json::from_str(&state_str).expect("parse state json");
        let pdl = json.get("pending_deep_link").expect("pending_deep_link");
        assert_eq!(pdl.get("valid").and_then(Value::as_bool), Some(true));
        assert_eq!(pdl.get("preview"), Some(&Value::Null));
        assert_eq!(pdl.get("kind").and_then(Value::as_str), Some("raw_ticket"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lobby_state_lock_is_not_held_across_checkpoint_save_and_restore() {
        let dir = unique_temp_dir("cp-nonblocking");
        let state = Arc::new(Mutex::new(
            LobbyState::new(
                dir.join("state"),
                None,
                dir.join("history.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state"),
        ));

        let host_resp = handle_api_host(
            &state,
            r#"{"world_name":"NonBlocking Lobby","manifold":"sphere","radius":64}"#,
        );
        assert_eq!(host_resp.get("ok").and_then(Value::as_bool), Some(true));

        // Populate live LoroWorldDoc objects so checkpoint saves write non-trivial data.
        {
            let guard = state.lock().unwrap();
            let owner_id = guard.identity.id();
            if let Some(ActiveSession::Hosting {
                host_session: Some(hs),
                ..
            }) = &guard.session
            {
                guard.runtime.block_on(async {
                    let w = hs.world().lock().await;
                    for i in 0..64 {
                        w.spawn_object(
                            None,
                            &format!("blake3:{i:064x}"),
                            [i as f64, 65.0, 0.0],
                            [0.0, 0.0, 0.0, 1.0],
                            [1.0, 1.0, 1.0],
                            &owner_id,
                        )
                        .unwrap();
                    }
                });
            }
        }

        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done_reader = Arc::clone(&done);
        let state_reader = Arc::clone(&state);
        let reader = thread::spawn(move || {
            let mut max_wait = Duration::ZERO;
            let mut polls = 0usize;
            while !done_reader.load(std::sync::atomic::Ordering::Relaxed) {
                let start = std::time::Instant::now();
                let _json = state_reader.lock().unwrap().state_json_string();
                let elapsed = start.elapsed();
                if elapsed > max_wait {
                    max_wait = elapsed;
                }
                polls += 1;
                thread::sleep(Duration::from_micros(500));
            }
            (polls, max_wait)
        });

        for i in 0..5 {
            let save_resp = handle_api_checkpoints_save(&state, &format!(r#"{{"name":"cp-{i}"}}"#));
            assert_eq!(save_resp.get("ok").and_then(Value::as_bool), Some(true));
        }
        let restore_resp = handle_api_checkpoints_restore(&state, r#"{"name":"cp-0"}"#);
        assert_eq!(restore_resp.get("ok").and_then(Value::as_bool), Some(true));

        done.store(true, std::sync::atomic::Ordering::Relaxed);
        let (polls, _max_wait) = reader.join().unwrap();
        assert!(polls > 0);

        state.lock().unwrap().clear_session();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_profile_updates_state_persists_across_restart_and_validates_inputs() {
        let dir = env::temp_dir().join(format!("lp_lobby_profile_test_{}", rand::random::<u64>()));
        let history_path = dir.join("linkpoint-worlds-history.json");

        let state = Arc::new(Mutex::new(
            LobbyState::new(
                dir.clone(),
                None,
                history_path.clone(),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state"),
        ));

        // Reject empty display name
        let err_empty = handle_api_profile(&state, r#"{"display_name":"   "}"#);
        assert_eq!(err_empty.get("ok").and_then(Value::as_bool), Some(false));

        // Reject oversized display name
        let too_long_name = json!({ "display_name": "a".repeat(MAX_SOCIAL_NAME_LEN + 1) });
        let err_name = handle_api_profile(&state, &too_long_name.to_string());
        assert_eq!(err_name.get("ok").and_then(Value::as_bool), Some(false));

        // Reject oversized bio
        let too_long_bio = json!({ "bio": "b".repeat(MAX_PROFILE_BIO_LEN + 1) });
        let err_bio = handle_api_profile(&state, &too_long_bio.to_string());
        assert_eq!(err_bio.get("ok").and_then(Value::as_bool), Some(false));

        // Reject out-of-range avatar preset
        let err_preset = handle_api_profile(&state, r#"{"default_avatar_preset_idx":9}"#);
        assert_eq!(err_preset.get("ok").and_then(Value::as_bool), Some(false));

        // Valid update persists and updates SocialNode + GET /api/state
        let ok_resp = handle_api_profile(
            &state,
            r#"{"display_name":"Nova Builder","bio":"Exploring spherical worlds","default_avatar_preset_idx":2}"#,
        );
        assert_eq!(ok_resp.get("ok").and_then(Value::as_bool), Some(true));

        let snap_str = state.lock().unwrap().state_json_string();
        let snap: Value = serde_json::from_str(&snap_str).unwrap();
        assert_eq!(
            snap.get("display_name").and_then(Value::as_str),
            Some("Nova Builder")
        );
        assert_eq!(
            snap.get("bio").and_then(Value::as_str),
            Some("Exploring spherical worlds")
        );
        assert_eq!(
            snap.get("default_avatar_preset_idx")
                .and_then(Value::as_u64),
            Some(2)
        );

        // Verify hosted and join client args forward profile path, display name, and avatar preset
        let join_args =
            build_join_client_args("lpticket1_test", &dir, &state.lock().unwrap().profile);
        assert_eq!(join_args[0], "join");
        assert_eq!(join_args[1], "lpticket1_test");
        assert!(join_args.contains(&"--profile-path".to_string()));
        assert!(join_args.contains(&dir.join(PROFILE_JSON_FILE).to_string_lossy().into_owned()));
        assert!(join_args.contains(&"--display-name".to_string()));
        assert!(join_args.contains(&"Nova Builder".to_string()));
        assert!(join_args.contains(&"--avatar-preset".to_string()));
        assert!(join_args.contains(&"2".to_string()));

        drop(state);

        // Restart lobby against the same state_dir and confirm profile persisted
        let mut restarted = LobbyState::new(
            dir.clone(),
            None,
            history_path,
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
            None,
            false,
            true,
        )
        .expect("reload lobby state");
        let restarted_snap: Value = serde_json::from_str(&restarted.state_json_string()).unwrap();
        assert_eq!(
            restarted_snap.get("display_name").and_then(Value::as_str),
            Some("Nova Builder")
        );
        assert_eq!(
            restarted_snap.get("bio").and_then(Value::as_str),
            Some("Exploring spherical worlds")
        );
        assert_eq!(
            restarted_snap
                .get("default_avatar_preset_idx")
                .and_then(Value::as_u64),
            Some(2)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safety_mute_block_override_and_peers_listing_persist_for_non_friends() {
        let dir = unique_temp_dir("safety-routes");
        let state_dir = dir.join("state");
        let history_path = dir.join("history.json");

        let state = Arc::new(Mutex::new(
            LobbyState::new(
                state_dir.clone(),
                None,
                history_path.clone(),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state"),
        ));

        let local_key = format_ed25519_key(state.lock().unwrap().identity.secret_key().public());
        let stranger_ep = iroh::SecretKey::generate().public();
        let stranger_key = format_ed25519_key(stranger_ep);

        // Self-block must be rejected.
        let self_block: Value = serde_json::from_str(&handle_api_social_block(
            &state,
            &json!({ "peer_key": local_key, "blocked": true }).to_string(),
        ))
        .unwrap();
        assert_eq!(self_block.get("ok").and_then(Value::as_bool), Some(false));

        // Mute, block, and set avatar override on a non-friend peer key.
        let mute_resp: Value = serde_json::from_str(&handle_api_social_mute(
            &state,
            &json!({ "peer_key": stranger_key, "muted": true }).to_string(),
        ))
        .unwrap();
        assert_eq!(mute_resp.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(mute_resp.get("muted").and_then(Value::as_bool), Some(true));

        let ov_resp: Value = serde_json::from_str(&handle_api_social_avatar_override(
            &state,
            &json!({ "peer_key": stranger_key, "override": "force_capsule" }).to_string(),
        ))
        .unwrap();
        assert_eq!(ov_resp.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            ov_resp.get("override").and_then(Value::as_str),
            Some("force_capsule")
        );

        let block_resp: Value = serde_json::from_str(&handle_api_social_block(
            &state,
            &json!({ "peer_key": stranger_key, "blocked": true }).to_string(),
        ))
        .unwrap();
        assert_eq!(block_resp.get("ok").and_then(Value::as_bool), Some(true));

        // GET /api/safety/peers returns the non-friend entry with all states.
        let list_resp: Value = serde_json::from_str(&handle_api_safety_peers(&state)).unwrap();
        assert_eq!(list_resp.get("ok").and_then(Value::as_bool), Some(true));
        let peers = list_resp
            .get("peers")
            .and_then(Value::as_array)
            .expect("peers array");
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].get("muted").and_then(Value::as_bool), Some(true));
        assert_eq!(peers[0].get("blocked").and_then(Value::as_bool), Some(true));
        assert_eq!(
            peers[0].get("is_friend").and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            peers[0].get("avatar_override").and_then(Value::as_str),
            Some("force_capsule")
        );

        // Reload lobby state from disk and verify federated vault persistence.
        drop(state);
        let reloaded = Arc::new(Mutex::new(
            LobbyState::new(
                state_dir,
                None,
                history_path,
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("reload lobby state"),
        ));
        let reloaded_list: Value =
            serde_json::from_str(&handle_api_safety_peers(&reloaded)).unwrap();
        let reloaded_peers = reloaded_list
            .get("peers")
            .and_then(Value::as_array)
            .expect("reloaded peers");
        assert_eq!(reloaded_peers.len(), 1);
        assert_eq!(
            reloaded_peers[0].get("muted").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            reloaded_peers[0].get("blocked").and_then(Value::as_bool),
            Some(true)
        );
        assert_eq!(
            reloaded_peers[0]
                .get("avatar_override")
                .and_then(Value::as_str),
            Some("force_capsule")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn safety_report_handler_validates_guards_and_delivers_signed_report() {
        let dir = unique_temp_dir("safety-report");
        let state_no_ep = Arc::new(Mutex::new(
            LobbyState::new(
                dir.join("state-no-ep"),
                None,
                dir.join("history-no-ep.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby without endpoint"),
        ));

        let local_key =
            format_ed25519_key(state_no_ep.lock().unwrap().identity.secret_key().public());
        let stranger_key = format_ed25519_key(iroh::SecretKey::generate().public());

        // Self-report must be rejected.
        let self_rep: Value = serde_json::from_str(&handle_api_safety_report(
            &state_no_ep,
            &json!({
                "target_type": "peer",
                "target_id": local_key,
                "category": "harassment",
                "notes": "self"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(self_rep.get("ok").and_then(Value::as_bool), Some(false));

        // Missing endpoint must return an actionable error.
        let missing_ep: Value = serde_json::from_str(&handle_api_safety_report(
            &state_no_ep,
            &json!({
                "target_type": "peer",
                "target_id": stranger_key,
                "category": "spam",
                "notes": "chat flood"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(missing_ep.get("ok").and_then(Value::as_bool), Some(false));
        assert!(missing_ep
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("")
            .contains("LINKPOINT_REPORT_ENDPOINT"));

        // Local mock moderation endpoint verifies delivered Ed25519 SignedAbuseReport.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_thread = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = stream.read(&mut buf).unwrap();
            let raw = String::from_utf8_lossy(&buf[..n]).to_string();
            let _ = stream.write_all(
                b"HTTP/1.1 201 Created\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
            );
            let _ = stream.flush();
            raw
        });

        let state_with_ep = Arc::new(Mutex::new(
            LobbyState::new(
                dir.join("state-with-ep"),
                None,
                dir.join("history-with-ep.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby with endpoint")
            .with_report_endpoint(Some(format!("http://{addr}/api/reports"))),
        ));

        let delivered: Value = serde_json::from_str(&handle_api_safety_report(
            &state_with_ep,
            &json!({
                "target_type": "world",
                "target_id": "world:aurora-42",
                "category": "misrated_content",
                "notes": "adult content in general world"
            })
            .to_string(),
        ))
        .unwrap();
        assert_eq!(delivered.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(delivered.get("status").and_then(Value::as_u64), Some(201));

        let raw_req = server_thread.join().unwrap();
        let body = raw_req.split("\r\n\r\n").nth(1).expect("HTTP request body");
        let parsed = SignedAbuseReport::from_json_str(body).expect("parse SignedAbuseReport");
        parsed.verify().expect("valid Ed25519 signature");
        assert_eq!(parsed.target_type, ReportTargetType::World);
        assert_eq!(parsed.target_id, "world:aurora-42");
        assert_eq!(parsed.category, ReportCategory::MisratedContent);
        assert_eq!(parsed.notes, "adult content in general world");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn accept_received_invite_retains_invite_on_join_error_and_removes_on_success() {
        let host_dir = unique_temp_dir("accept-invite-host");
        let guest_dir = unique_temp_dir("accept-invite-guest");

        let host_state = Arc::new(Mutex::new(
            LobbyState::new(
                host_dir.join("state"),
                Some("HostAlice".to_string()),
                host_dir.join("history.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create host lobby"),
        ));
        let guest_state = Arc::new(Mutex::new(
            LobbyState::new(
                guest_dir.join("state"),
                Some("GuestBob".to_string()),
                guest_dir.join("history.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create guest lobby"),
        ));

        let (host_social, host_rt, _) = social_handles(&host_state);
        let (guest_social, guest_rt, _) = social_handles(&guest_state);

        // Establish mutual friendship.
        let host_code = host_social.friend_code().encode();
        let host_did = host_social.did().to_string();
        let guest_did = guest_social.did().to_string();
        guest_rt
            .block_on(guest_social.send_friend_request(&host_code, None))
            .expect("send friend request");
        host_rt
            .block_on(host_social.accept_friend_request(&guest_did, false))
            .expect("accept friend request");

        // Host starts a TCP-backed WorldHost so perform_join exercises join_world_from_input.
        let host_signing_key = host_state.lock().unwrap().signing_key.clone();
        let cfg = WorldConfig::new_random(
            "Atomic Cove",
            ManifoldKind::Sphere,
            64.0,
            host_signing_key.verifying_key().to_bytes(),
        )
        .expect("create world config");
        let tcp_host = Arc::new(
            WorldHost::start(host_signing_key, cfg, "127.0.0.1:0").expect("start tcp world host"),
        );
        host_rt.block_on(host_social.set_hosted_world(Some(Arc::clone(&tcp_host))));

        let req_id_fail = guest_rt
            .block_on(guest_social.request_invite(&host_did, Some("First try".into())))
            .expect("request invite 1");
        host_rt
            .block_on(host_social.respond_invite_request(&req_id_fail, true))
            .expect("approve invite 1");

        // Rotate the host's topic so perform_join fails for the first invite.
        tcp_host.rotate_topic();

        let fail_body = serde_json::json!({ "request_id": req_id_fail }).to_string();
        let fail_resp_str = handle_api_social_accept_received_invite(&guest_state, &fail_body);
        let fail_resp: Value = serde_json::from_str(&fail_resp_str).expect("parse fail resp");
        assert_eq!(fail_resp.get("ok").and_then(Value::as_bool), Some(false));

        // The failed invite MUST still be present in /api/state for retry or dismissal.
        let state_after_fail: Value =
            serde_json::from_str(&guest_state.lock().unwrap().state_json_string())
                .expect("parse guest state");
        let received_after_fail = state_after_fail
            .get("received_invites")
            .and_then(Value::as_array)
            .expect("received_invites array");
        assert!(
            received_after_fail
                .iter()
                .any(|inv| inv.get("request_id").and_then(Value::as_str) == Some(&req_id_fail)),
            "approved invite must remain in /api/state after perform_join failure"
        );

        // Now request and approve a fresh valid invite; accepting it must succeed and remove it.
        let req_id_ok = guest_rt
            .block_on(guest_social.request_invite(&host_did, Some("Second try".into())))
            .expect("request invite 2");
        host_rt
            .block_on(host_social.respond_invite_request(&req_id_ok, true))
            .expect("approve invite 2");

        let ok_body = serde_json::json!({ "request_id": req_id_ok }).to_string();
        let ok_resp_str = handle_api_social_accept_received_invite(&guest_state, &ok_body);
        let ok_resp: Value = serde_json::from_str(&ok_resp_str).expect("parse ok resp");
        assert_eq!(ok_resp.get("ok").and_then(Value::as_bool), Some(true));

        let state_after_ok: Value =
            serde_json::from_str(&guest_state.lock().unwrap().state_json_string())
                .expect("parse guest state after ok");
        let received_after_ok = state_after_ok
            .get("received_invites")
            .and_then(Value::as_array)
            .expect("received_invites array");
        assert!(
            !received_after_ok
                .iter()
                .any(|inv| inv.get("request_id").and_then(Value::as_str) == Some(&req_id_ok)),
            "approved invite must be removed once perform_join succeeds"
        );

        host_state.lock().unwrap().clear_session();
        guest_state.lock().unwrap().clear_session();
        let _ = std::fs::remove_dir_all(&host_dir);
        let _ = std::fs::remove_dir_all(&guest_dir);
    }

    #[test]
    fn directory_api_lists_starter_catalog_manages_feeds_and_joins_verified_world() {
        let dir = unique_temp_dir("dir-api");
        let state = Arc::new(Mutex::new(
            LobbyState::new(
                dir.join("state"),
                None,
                dir.join("history.json"),
                DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
                None,
                false,
                true,
            )
            .expect("create lobby state"),
        ));

        // 1. Default query returns G-rated starter catalog entries offline
        let resp = handle_api_directory(&state, &[]);
        assert_eq!(resp.get("ok").and_then(Value::as_bool), Some(true));
        let entries = resp
            .get("entries")
            .and_then(Value::as_array)
            .expect("entries array");
        assert!(!entries.is_empty());
        // M-rated Twilight Observatory Lounge should be hidden by default
        assert!(
            !entries
                .iter()
                .any(|e| e.get("title").and_then(Value::as_str)
                    == Some("Twilight Observatory Lounge"))
        );

        // 2. Opting into M maturity reveals the M-rated world
        let resp_m = handle_api_directory(&state, &[("maturity".into(), "G,M".into())]);
        let entries_m = resp_m
            .get("entries")
            .and_then(Value::as_array)
            .expect("entries_m array");
        assert!(
            entries_m
                .iter()
                .any(|e| e.get("title").and_then(Value::as_str)
                    == Some("Twilight Observatory Lounge"))
        );

        // 3. Manage community feeds (rejects file://, accepts http://, removes cleanly)
        let bad_feed = handle_api_directory_feeds_post(&state, r#"{"url":"file:///etc/passwd"}"#);
        assert_eq!(bad_feed.get("ok").and_then(Value::as_bool), Some(false));

        let add_feed = handle_api_directory_feeds_post(
            &state,
            r#"{"url":"http://127.0.0.1:1/v1/worlds/index.json","name":"Offline Community"}"#,
        );
        assert_eq!(add_feed.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            handle_api_directory_feeds_list(&state)
                .get("feeds")
                .and_then(Value::as_array)
                .map(|a| a.len()),
            Some(1)
        );

        let rm_feed = handle_api_directory_feeds_post(
            &state,
            r#"{"action":"remove","url":"http://127.0.0.1:1/v1/worlds/index.json"}"#,
        );
        assert_eq!(rm_feed.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(rm_feed.get("removed").and_then(Value::as_bool), Some(true));

        // 4. Joining a Verified manifold starter world transitions lobby to ActiveSession::Joined
        let meadow = entries
            .iter()
            .find(|e| e.get("title").and_then(Value::as_str) == Some("Meadow Asteroid"))
            .expect("Meadow Asteroid present");
        assert_eq!(
            meadow.get("verification_state").and_then(Value::as_str),
            Some("verified")
        );
        let ticket = meadow
            .get("manifold")
            .and_then(|m| m.get("ticket"))
            .and_then(Value::as_str)
            .expect("manifold ticket");

        let join_body = json!({
            "input": ticket,
            "world_name": "Meadow Asteroid",
            "manifold": "sphere",
            "radius": 64.0,
            "world_seed": "42",
        })
        .to_string();
        let join_resp = handle_api_join(&state, &join_body);
        assert_eq!(join_resp.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            join_resp
                .get("world")
                .and_then(|w| w.get("world_name"))
                .and_then(Value::as_str),
            Some("Meadow Asteroid")
        );

        state.lock().unwrap().clear_session();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn send_http_includes_security_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");

        let handle = thread::spawn(move || {
            let (mut server_stream, _) = listener.accept().expect("accept");
            send_http(&mut server_stream, 200, "text/html; charset=utf-8", "ok");
        });

        let mut client = TcpStream::connect(addr).expect("connect");
        let mut raw = String::new();
        client.read_to_string(&mut raw).expect("read response");
        handle.join().expect("join");

        assert!(raw.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(raw.contains("\r\nX-Content-Type-Options: nosniff\r\n"));
        assert!(raw.contains("\r\nContent-Security-Policy: default-src 'self';"));
        assert!(raw.ends_with("\r\n\r\nok"));
    }
}
