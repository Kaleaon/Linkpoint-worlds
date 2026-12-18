//! `worlds-lobby`: Built-in Starter Lobby HTTP server, single-instance IPC launcher,
//! persistent identity & history manager, real `iroh` world host, managed 3D client
//! launcher, OS `linkpoint://join` custom URI handler, and P2P DID-signed social graph
//! (`friends.json`, `iroh` presence beacons, Join Friend, Request Invite).

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use worlds_core::crypto::{hex_encode, Keypair};
use worlds_core::history::{SavedWorldEntry, WorldHistoryStore};
use worlds_core::identity::{Identity, SAFETY_FILE};
use worlds_core::ipc::{default_ipc_socket_path, try_forward_uri, IpcServer};
use worlds_core::json::{self, obj, JsonValue};
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_host_with_key, bind_local_with_key, HostSession, MAX_PEERS};
use worlds_core::safety::PeerSafetyStore;
use worlds_core::signed_invite::{
    parse_join_input, InvitePayload, JoinInput, DEFAULT_HTTPS_FALLBACK_BASE, RAW_TICKET_PREFIX,
};
use worlds_core::social::{PresenceStatus, SocialNode};
use worlds_core::terrain::PlanetParams;
use worlds_core::transport::{join_world_from_input, WorldHost};
use worlds_core::world::{ManifoldKind, WorldConfig, WorldDoc, DEFAULT_WORLD_RADIUS_METERS};
use worlds_core::world_doc::WorldDoc as LoroWorldDoc;

const LOBBY_UI_HTML: &str = include_str!("ui.html");
const INVITE_FALLBACK_HTML: &str = include_str!("../../web/invite/index.html");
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
        invite: Box<InvitePayload>,
        client: ManagedClient,
    },
    Joined {
        doc: WorldDoc,
        invite_uri: String,
        client: ManagedClient,
    },
}

struct PendingDeepLink {
    raw_uri: String,
    kind: &'static str,
    preview: Option<JsonValue>,
    host_fingerprint: Option<String>,
    error: Option<String>,
}

struct LobbyState {
    runtime: Arc<tokio::runtime::Runtime>,
    identity: Identity,
    keypair: Keypair,
    display_name: String,
    https_fallback_base: String,
    client_bin: Option<PathBuf>,
    launch_client: bool,
    session: Option<ActiveSession>,
    pending_deep_link: Option<PendingDeepLink>,
    history: WorldHistoryStore,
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
        let keypair = identity.to_crypto_keypair();
        let resolved_name = identity.display_name.clone();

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

        Ok(Self {
            runtime,
            identity,
            keypair,
            display_name: resolved_name,
            https_fallback_base,
            client_bin,
            launch_client,
            session: None,
            pending_deep_link: None,
            history: WorldHistoryStore::load_or_empty(history_path),
            social: Arc::new(social),
        })
    }

    fn clear_session(&mut self) {
        if let Some(mut session) = self.session.take() {
            match &mut session {
                ActiveSession::Hosting {
                    host_session,
                    client,
                    ..
                } => {
                    client.stop();
                    if let Some(hs) = host_session.take() {
                        self.runtime.block_on(hs.shutdown());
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
                    host_fingerprint: Some(hex_encode(&invite.host_pubkey[..8])),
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
                    host_fingerprint: Some(hex_encode(&ticket.node_id[..8])),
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
            }) => {
                let config = host.current_config();
                let peer_count = host_session
                    .as_ref()
                    .map(|hs| self.runtime.block_on(hs.peer_count()))
                    .unwrap_or(0);
                let client_status = client.poll_status();
                let s = obj(vec![
                    ("role", JsonValue::String("host".into())),
                    ("world", config.to_json()),
                    ("peer_count", JsonValue::Number(peer_count as f64)),
                    ("client_status", JsonValue::String(client_status)),
                ]);
                let inv = obj(vec![
                    ("custom_uri", JsonValue::String(invite.to_custom_uri())),
                    (
                        "https_url",
                        JsonValue::String(invite.to_https_url(&fallback_base)),
                    ),
                    ("raw_ticket", JsonValue::String(invite.ticket.clone())),
                ]);
                (s, inv)
            }
            Some(ActiveSession::Joined {
                doc,
                invite_uri,
                client,
            }) => {
                let client_status = client.poll_status();
                let s = obj(vec![
                    ("role", JsonValue::String("guest".into())),
                    ("world", doc.config.to_json()),
                    ("client_status", JsonValue::String(client_status)),
                ]);
                let inv = obj(vec![
                    ("custom_uri", JsonValue::String(invite_uri.clone())),
                    ("https_url", JsonValue::String(invite_uri.clone())),
                    ("raw_ticket", JsonValue::String(String::new())),
                ]);
                (s, inv)
            }
            None => (JsonValue::Null, JsonValue::Null),
        };

        let pending_val = match &self.pending_deep_link {
            Some(p) => obj(vec![
                ("raw_uri", JsonValue::String(p.raw_uri.clone())),
                ("kind", JsonValue::String(p.kind.to_string())),
                ("valid", JsonValue::Bool(p.error.is_none())),
                ("preview", p.preview.clone().unwrap_or(JsonValue::Null)),
                (
                    "host_fingerprint",
                    p.host_fingerprint
                        .as_ref()
                        .map(|f| JsonValue::String(f.clone()))
                        .unwrap_or(JsonValue::Null),
                ),
                (
                    "error",
                    p.error
                        .as_ref()
                        .map(|e| JsonValue::String(e.clone()))
                        .unwrap_or(JsonValue::Null),
                ),
            ]),
            None => JsonValue::Null,
        };

        let base_str = obj(vec![
            (
                "identity_fingerprint",
                JsonValue::String(self.keypair.fingerprint()),
            ),
            (
                "display_name",
                JsonValue::String(self.identity.display_name.clone()),
            ),
            ("session", session_val),
            ("invite", invite_val),
            ("pending_deep_link", pending_val),
            ("history", self.history.to_json()),
        ])
        .to_json_string();

        let mut merged: serde_json::Value =
            serde_json::from_str(&base_str).unwrap_or_else(|_| serde_json::json!({}));
        let social_snap = self.social.snapshot();
        if let Some(map) = merged.as_object_mut() {
            map.insert(
                "did".into(),
                serde_json::Value::String(social_snap.did.clone()),
            );
            map.insert(
                "display_name".into(),
                serde_json::Value::String(social_snap.display_name.clone()),
            );
            map.insert(
                "friend_code".into(),
                serde_json::Value::String(social_snap.friend_code.clone()),
            );
            map.insert(
                "presence_status".into(),
                serde_json::to_value(social_snap.presence_status)
                    .unwrap_or(serde_json::Value::String("online".into())),
            );
            map.insert(
                "friends".into(),
                serde_json::to_value(&social_snap.friends).unwrap_or(serde_json::json!([])),
            );
            map.insert(
                "pending_friend_requests".into(),
                serde_json::to_value(&social_snap.pending_friend_requests)
                    .unwrap_or(serde_json::json!([])),
            );
            map.insert(
                "pending_invite_requests".into(),
                serde_json::to_value(&social_snap.pending_invite_requests)
                    .unwrap_or(serde_json::json!([])),
            );
            map.insert(
                "received_invites".into(),
                serde_json::to_value(&social_snap.received_invites)
                    .unwrap_or(serde_json::json!([])),
            );
            map.insert(
                "blocked_peers".into(),
                serde_json::to_value(&social_snap.blocked_peers).unwrap_or(serde_json::json!([])),
            );
        }
        serde_json::to_string(&merged).unwrap_or(base_str)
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
    let mut state_dir = default_data_dir();
    let mut display_name: Option<String> = None;
    let mut history_file_override: Option<PathBuf> = None;
    let mut fallback_base = DEFAULT_HTTPS_FALLBACK_BASE.to_string();
    let mut incoming_uri: Option<String> = None;
    let mut register_uri_mode = false;
    let mut client_bin: Option<PathBuf> = None;
    let mut launch_client = true;
    let mut local_social = false;

    let mut args = iter.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "register-uri" => register_uri_mode = true,
            "--local-social" => local_social = true,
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
/// falling back to a local `iroh` endpoint if external relays are unreachable (e.g. offline/sandbox).
async fn bind_iroh_host_endpoint(secret: iroh::SecretKey) -> Result<iroh::Endpoint, String> {
    match tokio::time::timeout(
        Duration::from_secs(4),
        bind_host_with_key(Some(secret.clone())),
    )
    .await
    {
        Ok(Ok(ep)) => Ok(ep),
        _ => match bind_local_with_key(Some(secret.clone())).await {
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
        },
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
        Ok(s) => s,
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
    let path = parts[1].split('?').next().unwrap_or("/");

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
        ("GET", "/api/state") => {
            let payload = state.lock().unwrap().state_json_string();
            send_http(&mut stream, 200, "application/json", &payload);
        }
        ("POST", "/api/host") => {
            let resp = handle_api_host(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/preview") => {
            let resp = handle_api_preview(&body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/join") => {
            let resp = handle_api_join(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/rotate-topic") => {
            let resp = handle_api_rotate_topic(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/lock") => {
            let resp = handle_api_lock(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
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
                &obj(vec![("ok", JsonValue::Bool(true))]).to_json_string(),
            );
        }
        ("POST", "/api/bookmark") => {
            let resp = handle_api_bookmark(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/ipc/confirm") => {
            let resp = handle_api_ipc_confirm(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/ipc/dismiss") => {
            state.lock().unwrap().pending_deep_link = None;
            send_http(
                &mut stream,
                200,
                "application/json",
                &obj(vec![("ok", JsonValue::Bool(true))]).to_json_string(),
            );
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
        ("POST", "/api/social/trust") => {
            let resp = handle_api_social_trust(&state, &body_str);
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
        _ => send_http(&mut stream, 404, "text/plain", "Not Found"),
    }
}

fn handle_api_host(state: &Arc<Mutex<LobbyState>>, body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let name = val
        .get("world_name")
        .and_then(JsonValue::as_str)
        .unwrap_or("");
    let manifold = val
        .get("manifold")
        .and_then(JsonValue::as_str)
        .and_then(ManifoldKind::from_str_loose)
        .unwrap_or(ManifoldKind::Sphere);
    let radius = val
        .get("radius")
        .and_then(JsonValue::as_f64)
        .unwrap_or(DEFAULT_WORLD_RADIUS_METERS);

    let (cfg, secret_key, owner_id, runtime, social) = {
        let mut guard = state.lock().unwrap();
        let cfg = match WorldConfig::new_random(name, manifold, radius, guard.keypair.public) {
            Ok(c) => c,
            Err(e) => return api_err(&e.to_string()),
        };
        guard.clear_session();
        (
            cfg,
            guard.identity.secret_key(),
            guard.identity.id(),
            Arc::clone(&guard.runtime),
            Arc::clone(&guard.social),
        )
    };

    let endpoint = match runtime.block_on(bind_iroh_host_endpoint(secret_key)) {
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
    let host_session =
        runtime.block_on(async { HostSession::start(endpoint, world_doc, MAX_PEERS, None) });
    let ticket = host_session.ticket();

    let (resp, host_for_social) = {
        let mut guard = state.lock().unwrap();
        let host = Arc::new(WorldHost::from_iroh_ticket(
            guard.keypair.clone(),
            cfg.clone(),
            ticket,
        ));
        let invite = host.create_invite(None);
        let https_url = invite.to_https_url(&guard.https_fallback_base);
        let custom_uri = invite.to_custom_uri();
        let raw_ticket = invite.ticket.clone();

        let client_args = vec![
            "host".to_string(),
            "--seed".to_string(),
            cfg.world_seed.to_string(),
            "--radius".to_string(),
            format!("{:.1}", cfg.radius),
        ];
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
            invite: Box::new(invite),
            client,
        });

        let resp = obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("world", cfg.to_json()),
            ("client_status", JsonValue::String(client_status)),
            (
                "invite",
                obj(vec![
                    ("custom_uri", JsonValue::String(custom_uri)),
                    ("https_url", JsonValue::String(https_url)),
                    ("raw_ticket", JsonValue::String(raw_ticket)),
                ]),
            ),
        ]);
        (resp, host_for_social)
    };

    runtime.block_on(social.set_hosted_world(Some(host_for_social)));
    resp
}

fn handle_api_preview(body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let input = val.get("input").and_then(JsonValue::as_str).unwrap_or("");
    match parse_join_input(input) {
        Ok(JoinInput::Invite(invite)) => obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("kind", JsonValue::String("invite".into())),
            ("preview", invite.to_preview_json()),
        ]),
        Ok(JoinInput::LegacyInvite(legacy)) => obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("kind", JsonValue::String("legacy_invite".into())),
            ("preview", legacy.to_preview_json()),
        ]),
        Ok(JoinInput::RawTicket(ticket)) => obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("kind", JsonValue::String("raw_ticket".into())),
            (
                "host_fingerprint",
                JsonValue::String(hex_encode(&ticket.node_id[..8])),
            ),
            (
                "addrs",
                JsonValue::Array(ticket.addrs.into_iter().map(JsonValue::String).collect()),
            ),
        ]),
        Err(e) => api_err(&e.to_string()),
    }
}

fn handle_api_join(state: &Arc<Mutex<LobbyState>>, body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let input = val.get("input").and_then(JsonValue::as_str).unwrap_or("");
    let default_name = state.lock().unwrap().display_name.clone();
    let guest_name = val
        .get("guest_name")
        .and_then(JsonValue::as_str)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&default_name);

    perform_join(state, input, guest_name)
}

fn perform_join(state: &Arc<Mutex<LobbyState>>, input: &str, guest_name: &str) -> JsonValue {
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
                    world_name: "Friend's World".to_string(),
                    manifold: ManifoldKind::Sphere,
                    radius: DEFAULT_WORLD_RADIUS_METERS,
                    world_seed: 0,
                    gen_version: 1,
                    topic_id: [0u8; 32],
                    owner_pubkey: ticket.node_id,
                    locked: false,
                };
                (WorldDoc::new(cfg), trimmed)
            }
        }
    };

    let cfg = doc.config.clone();
    let (client_status, social, rt) = {
        let mut guard = state.lock().unwrap();
        guard.clear_session();

        let client_args = vec!["join".to_string(), ticket_str];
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

    obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("world", cfg.to_json()),
        ("client_status", JsonValue::String(client_status)),
    ])
}

fn handle_api_rotate_topic(state: &Arc<Mutex<LobbyState>>) -> JsonValue {
    let mut guard = state.lock().unwrap();
    let fallback_base = guard.https_fallback_base.clone();
    if let Some(ActiveSession::Hosting { host, invite, .. }) = &mut guard.session {
        host.rotate_topic();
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
        obj(vec![
            ("ok", JsonValue::Bool(true)),
            (
                "topic_fingerprint",
                JsonValue::String(cfg.topic_fingerprint()),
            ),
            ("https_url", JsonValue::String(https_url)),
            ("custom_uri", JsonValue::String(custom_uri)),
        ])
    } else {
        api_err("No hosted world is active.")
    }
}

fn handle_api_lock(state: &Arc<Mutex<LobbyState>>, body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let locked = val
        .get("locked")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    let (resp, social, rt) = {
        let mut guard = state.lock().unwrap();
        if let Some(ActiveSession::Hosting { host, .. }) = &mut guard.session {
            host.set_locked(locked);
            (
                obj(vec![
                    ("ok", JsonValue::Bool(true)),
                    ("locked", JsonValue::Bool(locked)),
                ]),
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

fn handle_api_bookmark(state: &Arc<Mutex<LobbyState>>, body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid request: {e}")),
    };
    let id = val.get("id").and_then(JsonValue::as_str).unwrap_or("");
    let bookmarked = val
        .get("bookmarked")
        .and_then(JsonValue::as_bool)
        .unwrap_or(true);
    let mut guard = state.lock().unwrap();
    match guard.history.set_bookmarked(id, bookmarked) {
        Ok(found) => obj(vec![("ok", JsonValue::Bool(found))]),
        Err(e) => api_err(&e.to_string()),
    }
}

fn handle_api_ipc_confirm(state: &Arc<Mutex<LobbyState>>) -> JsonValue {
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
            perform_join(state, &uri, &display_name).to_json_string()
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
    match rt.block_on(social.respond_invite_request(request_id, approve)) {
        Ok(_) => json_ok(serde_json::json!({ "ok": true, "approved": approve })),
        Err(e) => json_err(&e.to_string()),
    }
}

fn handle_api_social_accept_received_invite(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let request_id = val.get("request_id").and_then(|v| v.as_str()).unwrap_or("");
    let (social, _, display_name) = social_handles(state);
    let Some(received) = social.take_received_invite(request_id) else {
        return json_err("Approved invite not found.");
    };
    perform_join(state, &received.invite_uri, &display_name).to_json_string()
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

fn handle_api_social_block(state: &Arc<Mutex<LobbyState>>, body: &str) -> String {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return json_err("Invalid JSON");
    };
    let peer_did = val.get("peer_did").and_then(|v| v.as_str()).unwrap_or("");
    let blocked = val.get("blocked").and_then(|v| v.as_bool()).unwrap_or(true);
    let (social, _, _) = social_handles(state);
    let res = if blocked {
        social.block_peer(peer_did)
    } else {
        social.unblock_peer(peer_did)
    };
    match res {
        Ok(()) => json_ok(serde_json::json!({ "ok": true, "blocked": blocked })),
        Err(e) => json_err(&e.to_string()),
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

fn api_err(message: &str) -> JsonValue {
    obj(vec![
        ("ok", JsonValue::Bool(false)),
        ("error", JsonValue::String(message.to_string())),
    ])
}

fn send_http(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        _ => "Error",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(resp.as_bytes());
    let _ = stream.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let dir = env::temp_dir().join(format!(
            "lp_lobby_persist_test_{}",
            worlds_core::crypto::random_u64()
        ));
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
        let fp1 = state1.lock().unwrap().keypair.fingerprint();

        let host_resp = handle_api_host(
            &state1,
            r#"{"world_name":"Persistent Haven","manifold":"sphere","radius":64}"#,
        );
        assert_eq!(host_resp.get("ok").and_then(JsonValue::as_bool), Some(true));
        let custom_uri = host_resp
            .get("invite")
            .and_then(|i| i.get("custom_uri"))
            .and_then(JsonValue::as_str)
            .expect("custom_uri");
        assert!(custom_uri.starts_with("linkpoint://join#"));
        let https_url = host_resp
            .get("invite")
            .and_then(|i| i.get("https_url"))
            .and_then(JsonValue::as_str)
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
        assert_eq!(state2.keypair.fingerprint(), fp1);
        assert_eq!(state2.history.entries().len(), 1);
        assert_eq!(state2.history.entries()[0].world_name, "Persistent Haven");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queue_deep_link_marks_valid_raw_ticket_without_preview_as_valid() {
        let dir = env::temp_dir().join(format!(
            "lp_lobby_raw_ticket_test_{}",
            worlds_core::crypto::random_u64()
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
        let json = json::parse(&state_str).expect("parse state json");
        let pdl = json.get("pending_deep_link").expect("pending_deep_link");
        assert_eq!(pdl.get("valid").and_then(JsonValue::as_bool), Some(true));
        assert_eq!(pdl.get("preview"), Some(&JsonValue::Null));
        assert_eq!(
            pdl.get("kind").and_then(JsonValue::as_str),
            Some("raw_ticket")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
