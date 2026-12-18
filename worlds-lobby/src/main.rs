//! `worlds-lobby`: Built-in Starter Lobby HTTP server, single-instance IPC launcher,
//! OS `linkpoint://join` custom URI handler, and P2P DID-signed social graph
//! (`friends.json`, `iroh` presence beacons, Join Friend, Request Invite).

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use worlds_core::crdt::CheckpointMeta;
use worlds_core::crypto::Keypair;
use worlds_core::history::{SavedWorldEntry, WorldHistoryStore};
use worlds_core::identity::{default_state_dir, Identity, SAFETY_FILE};
use worlds_core::ipc::{default_ipc_socket_path, try_forward_uri, IpcServer};
use worlds_core::json::{self, obj, JsonValue};
use worlds_core::safety::PeerSafetyStore;
use worlds_core::signed_invite::{
    parse_join_input, InvitePayload, JoinInput, DEFAULT_HTTPS_FALLBACK_BASE,
};
use worlds_core::social::{PresenceStatus, SocialNode};
use worlds_core::transport::{join_world_from_input, WorldHost};
use worlds_core::world::{ManifoldKind, WorldConfig, WorldDoc, DEFAULT_WORLD_RADIUS_METERS};

const LOBBY_UI_HTML: &str = include_str!("ui.html");
const INVITE_FALLBACK_HTML: &str = include_str!("../../web/invite/index.html");

enum ActiveSession {
    Hosting {
        host: Arc<WorldHost>,
        invite: InvitePayload,
    },
    Joined {
        doc: WorldDoc,
        invite_uri: String,
    },
}

struct PendingDeepLink {
    raw_uri: String,
    preview: Option<InvitePayload>,
    error: Option<String>,
}

struct LobbyState {
    keypair: Keypair,
    display_name: String,
    https_fallback_base: String,
    state_dir: PathBuf,
    session: Option<ActiveSession>,
    pending_deep_link: Option<PendingDeepLink>,
    history: WorldHistoryStore,
    social: Arc<SocialNode>,
    runtime: Arc<tokio::runtime::Runtime>,
}

impl LobbyState {
    fn new(
        state_dir: PathBuf,
        display_name: Option<String>,
        history_path: PathBuf,
        https_fallback_base: String,
        local_social: bool,
    ) -> Self {
        let identity = Identity::load_or_create(&state_dir, display_name.as_deref())
            .expect("failed to load or create persistent federated identity");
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
                .expect("failed to start tokio runtime for social node"),
        );

        let social = runtime
            .block_on(SocialNode::start_default(
                &identity,
                &state_dir,
                Arc::clone(&safety),
                local_social,
            ))
            .expect("failed to start iroh social node");
        Self {
            keypair,
            display_name: resolved_name,
            https_fallback_base,
            state_dir,
            session: None,
            pending_deep_link: None,
            history: WorldHistoryStore::load_or_empty(history_path),
            social: Arc::new(social),
            runtime,
        }
    }

    fn queue_deep_link(&mut self, uri: String) {
        match parse_join_input(&uri) {
            Ok(JoinInput::Invite(invite)) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    preview: Some(invite),
                    error: None,
                });
            }
            Ok(JoinInput::RawTicket(_)) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    preview: None,
                    error: None,
                });
            }
            Err(e) => {
                self.pending_deep_link = Some(PendingDeepLink {
                    raw_uri: uri,
                    preview: None,
                    error: Some(e.to_string()),
                });
            }
        }
    }

    fn state_json_string(&self) -> String {
        let (session_val, invite_val) = match &self.session {
            Some(ActiveSession::Hosting { host, invite }) => {
                let doc = host.current_doc();
                let s = obj(vec![
                    ("role", JsonValue::String("host".into())),
                    ("world", doc.config.to_json()),
                    (
                        "guests",
                        JsonValue::Array(
                            host.connected_guests()
                                .into_iter()
                                .map(JsonValue::String)
                                .collect(),
                        ),
                    ),
                    (
                        "checkpoints",
                        JsonValue::Array(
                            host.list_checkpoints()
                                .iter()
                                .map(checkpoint_meta_to_json)
                                .collect(),
                        ),
                    ),
                ]);
                let inv = obj(vec![
                    ("custom_uri", JsonValue::String(invite.to_custom_uri())),
                    (
                        "https_url",
                        JsonValue::String(invite.to_https_url(&self.https_fallback_base)),
                    ),
                    ("raw_ticket", JsonValue::String(invite.ticket.clone())),
                ]);
                (s, inv)
            }
            Some(ActiveSession::Joined { doc, invite_uri }) => {
                let s = obj(vec![
                    ("role", JsonValue::String("guest".into())),
                    ("world", doc.config.to_json()),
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
                ("valid", JsonValue::Bool(p.error.is_none())),
                (
                    "preview",
                    p.preview
                        .as_ref()
                        .map(InvitePayload::to_preview_json)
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

struct CliOptions {
    port: u16,
    ipc_socket: PathBuf,
    state_dir: PathBuf,
    display_name: Option<String>,
    history_file: PathBuf,
    fallback_base: String,
    incoming_uri: Option<String>,
    register_uri_mode: bool,
    local_social: bool,
}

fn parse_cli() -> CliOptions {
    let mut port: u16 = 7878;
    let mut ipc_socket = default_ipc_socket_path();
    let mut state_dir = default_state_dir();
    let mut display_name: Option<String> = None;
    let mut history_file: Option<PathBuf> = None;
    let mut fallback_base = DEFAULT_HTTPS_FALLBACK_BASE.to_string();
    let mut incoming_uri: Option<String> = None;
    let mut register_uri_mode = false;
    let mut local_social = false;

    let mut args = env::args().skip(1);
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
            "--state" | "--state-dir" => {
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
                    history_file = Some(PathBuf::from(p));
                }
            }
            "--fallback-base" => {
                if let Some(u) = args.next() {
                    fallback_base = u;
                }
            }
            other => {
                if other.starts_with("linkpoint://")
                    || other.starts_with("https://")
                    || other.starts_with("http://")
                    || other.starts_with("lpticket1_")
                {
                    incoming_uri = Some(other.to_string());
                }
            }
        }
    }

    let history_file = history_file.unwrap_or_else(|| state_dir.join("history.json"));

    CliOptions {
        port,
        ipc_socket,
        state_dir,
        display_name,
        history_file,
        fallback_base,
        incoming_uri,
        register_uri_mode,
        local_social,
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
                    "Forwarded deep link to running Linkpoint Worlds instance: {}",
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

    let state = Arc::new(Mutex::new(LobbyState::new(
        opts.state_dir.clone(),
        opts.display_name,
        opts.history_file,
        opts.fallback_base,
        opts.local_social,
    )));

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
        println!("State dir: {}", opts.state_dir.display());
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
                guard.session = None;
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
        ("GET", "/api/checkpoints") => {
            let resp = handle_api_checkpoints_list(&state);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/checkpoints/save") => {
            let resp = handle_api_checkpoints_save(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
        }
        ("POST", "/api/checkpoints/restore") => {
            let resp = handle_api_checkpoints_restore(&state, &body_str);
            send_http(&mut stream, 200, "application/json", &resp.to_json_string());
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
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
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

    let (resp, host_arc, social, rt) = {
        let mut guard = state.lock().unwrap();
        let cfg = match WorldConfig::new_random(name, manifold, radius, guard.keypair.public) {
            Ok(c) => c,
            Err(e) => return api_err(&e.to_string()),
        };

        let host = match WorldHost::start_with_state_dir(
            guard.keypair.clone(),
            cfg.clone(),
            "127.0.0.1:0",
            &guard.state_dir,
        ) {
            Ok(h) => Arc::new(h),
            Err(e) => return api_err(&format!("Could not start world host: {e}")),
        };
        let invite = host.create_invite(None);
        let https_url = invite.to_https_url(&guard.https_fallback_base);
        let custom_uri = invite.to_custom_uri();
        let raw_ticket = invite.ticket.clone();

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
        let social = Arc::clone(&guard.social);
        let rt = Arc::clone(&guard.runtime);
        guard.session = Some(ActiveSession::Hosting { host, invite });

        let resp = obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("world", cfg.to_json()),
            (
                "invite",
                obj(vec![
                    ("custom_uri", JsonValue::String(custom_uri)),
                    ("https_url", JsonValue::String(https_url)),
                    ("raw_ticket", JsonValue::String(raw_ticket)),
                ]),
            ),
        ]);
        (resp, host_for_social, social, rt)
    };

    rt.block_on(social.set_hosted_world(Some(host_arc)));
    resp
}

fn handle_api_preview(body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let input = val.get("input").and_then(JsonValue::as_str).unwrap_or("");
    match parse_join_input(input) {
        Ok(JoinInput::Invite(invite)) => obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("kind", JsonValue::String("invite".into())),
            ("preview", invite.to_preview_json()),
        ]),
        Ok(JoinInput::RawTicket(ticket)) => obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("kind", JsonValue::String("raw_ticket".into())),
            (
                "host_fingerprint",
                JsonValue::String(worlds_core::crypto::hex_encode(&ticket.node_id[..8])),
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
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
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
    let doc = match join_world_from_input(input, guest_name) {
        Ok(d) => d,
        Err(e) => return api_err(&e.to_string()),
    };

    let cfg = doc.config.clone();
    let (social, rt) = {
        let mut guard = state.lock().unwrap();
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
        });
        (Arc::clone(&guard.social), Arc::clone(&guard.runtime))
    };
    rt.block_on(social.set_hosted_world(None));

    obj(vec![
        ("ok", JsonValue::Bool(true)),
        ("world", cfg.to_json()),
    ])
}

fn handle_api_rotate_topic(state: &Arc<Mutex<LobbyState>>) -> JsonValue {
    let mut guard = state.lock().unwrap();
    let fallback_base = guard.https_fallback_base.clone();
    if let Some(ActiveSession::Hosting { host, invite }) = &mut guard.session {
        host.rotate_topic();
        let next_invite = host.create_invite(None);
        let cfg = host.current_config();
        let custom_uri = next_invite.to_custom_uri();
        let https_url = next_invite.to_https_url(&fallback_base);
        *invite = next_invite;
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
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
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
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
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
            None => return api_err("No pending deep link to confirm."),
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

fn checkpoint_meta_to_json(meta: &CheckpointMeta) -> JsonValue {
    obj(vec![
        ("name", JsonValue::String(meta.name.clone())),
        (
            "created_at_unix_secs",
            JsonValue::Number(meta.created_at_unix_secs as f64),
        ),
        ("acl_epoch", JsonValue::Number(meta.acl_epoch as f64)),
        (
            "snapshot_bytes_len",
            JsonValue::Number(meta.snapshot_bytes_len as f64),
        ),
        ("automatic", JsonValue::Bool(meta.automatic)),
    ])
}

fn handle_api_checkpoints_list(state: &Arc<Mutex<LobbyState>>) -> JsonValue {
    let guard = state.lock().unwrap();
    if let Some(ActiveSession::Hosting { host, .. }) = &guard.session {
        let items: Vec<JsonValue> = host
            .list_checkpoints()
            .iter()
            .map(checkpoint_meta_to_json)
            .collect();
        obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("checkpoints", JsonValue::Array(items)),
        ])
    } else {
        api_err("No hosted world is active.")
    }
}

fn handle_api_checkpoints_save(state: &Arc<Mutex<LobbyState>>, body: &str) -> JsonValue {
    let val = if body.trim().is_empty() {
        obj(vec![])
    } else {
        match json::parse(body) {
            Ok(v) => v,
            Err(e) => return api_err(&format!("Invalid JSON: {e}")),
        }
    };
    let name = val.get("name").and_then(JsonValue::as_str);
    let automatic = val
        .get("automatic")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false);
    let guard = state.lock().unwrap();
    if let Some(ActiveSession::Hosting { host, .. }) = &guard.session {
        match host.save_checkpoint(name, automatic) {
            Ok(meta) => obj(vec![
                ("ok", JsonValue::Bool(true)),
                ("checkpoint", checkpoint_meta_to_json(&meta)),
            ]),
            Err(e) => api_err(&e),
        }
    } else {
        api_err("No hosted world is active.")
    }
}

fn handle_api_checkpoints_restore(state: &Arc<Mutex<LobbyState>>, body: &str) -> JsonValue {
    let val = match json::parse(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let Some(name) = val
        .get("name")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return api_err("Missing required 'name' field.");
    };
    let guard = state.lock().unwrap();
    if let Some(ActiveSession::Hosting { host, .. }) = &guard.session {
        match host.restore_checkpoint(name) {
            Ok((meta, doc)) => obj(vec![
                ("ok", JsonValue::Bool(true)),
                ("restored", checkpoint_meta_to_json(&meta)),
                ("world", doc.config.to_json()),
                ("revision", JsonValue::Number(doc.revision as f64)),
            ]),
            Err(e) => api_err(&e),
        }
    } else {
        api_err("No hosted world is active.")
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
        let state = Arc::new(Mutex::new(LobbyState::new(
            dir.join("state"),
            None,
            dir.join("history.json"),
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
            true,
        )));

        // Without an active hosted world, all checkpoint routes reject.
        assert_eq!(
            handle_api_checkpoints_list(&state)
                .get("ok")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            handle_api_checkpoints_save(&state, r#"{"name":"before"}"#)
                .get("ok")
                .and_then(JsonValue::as_bool),
            Some(false)
        );
        assert_eq!(
            handle_api_checkpoints_restore(&state, r#"{"name":"before"}"#)
                .get("ok")
                .and_then(JsonValue::as_bool),
            Some(false)
        );

        // Start a hosted world.
        let host_resp = handle_api_host(
            &state,
            r#"{"world_name":"Checkpoint Island","manifold":"sphere","radius":64}"#,
        );
        assert_eq!(host_resp.get("ok").and_then(JsonValue::as_bool), Some(true));

        // Add an initial object and save a named checkpoint.
        {
            let guard = state.lock().unwrap();
            if let Some(ActiveSession::Hosting { host, .. }) = &guard.session {
                host.upsert_scene_object("obj-1", "monument");
            }
        }
        let save_resp = handle_api_checkpoints_save(&state, r#"{"name":"before_grief"}"#);
        assert_eq!(save_resp.get("ok").and_then(JsonValue::as_bool), Some(true));

        // List checkpoints shows our saved checkpoint.
        let list_resp = handle_api_checkpoints_list(&state);
        assert_eq!(list_resp.get("ok").and_then(JsonValue::as_bool), Some(true));
        let list_json = list_resp.to_json_string();
        assert!(list_json.contains("before_grief"));

        // Mutate scene and lock the world, then restore checkpoint.
        {
            let guard = state.lock().unwrap();
            if let Some(ActiveSession::Hosting { host, .. }) = &guard.session {
                host.upsert_scene_object("obj-2", "grief-junk");
                host.set_locked(true);
            }
        }
        let restore_resp = handle_api_checkpoints_restore(&state, r#"{"name":"before_grief"}"#);
        assert_eq!(
            restore_resp.get("ok").and_then(JsonValue::as_bool),
            Some(true)
        );

        // Scene reverted to obj-1 only, while lock state remained intact.
        {
            let guard = state.lock().unwrap();
            if let Some(ActiveSession::Hosting { host, .. }) = &guard.session {
                let doc = host.current_doc();
                assert_eq!(doc.scene_objects.len(), 1);
                assert!(doc.scene_objects.contains_key("obj-1"));
                assert!(!doc.scene_objects.contains_key("obj-2"));
                assert!(doc.config.locked);
            } else {
                panic!("expected active hosting session");
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
