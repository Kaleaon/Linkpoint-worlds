//! `worlds-lobby`: Built-in Starter Lobby HTTP server, single-instance IPC launcher,
//! and OS `linkpoint://join` custom URI handler for Linkpoint Worlds.

use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use worlds_core::crdt::CheckpointMeta;
use worlds_core::crypto::Keypair;
use worlds_core::history::{SavedWorldEntry, WorldHistoryStore};
use worlds_core::ipc::{default_ipc_socket_path, try_forward_uri, IpcServer};
use worlds_core::json::{self, obj, JsonValue};
use worlds_core::signed_invite::{
    parse_join_input, InvitePayload, JoinInput, DEFAULT_HTTPS_FALLBACK_BASE,
};
use worlds_core::transport::{join_world_from_input, WorldHost};
use worlds_core::world::{ManifoldKind, WorldConfig, WorldDoc, DEFAULT_WORLD_RADIUS_METERS};

const LOBBY_UI_HTML: &str = include_str!("ui.html");
const INVITE_FALLBACK_HTML: &str = include_str!("../../web/invite/index.html");

enum ActiveSession {
    Hosting {
        host: WorldHost,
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
    https_fallback_base: String,
    state_dir: PathBuf,
    session: Option<ActiveSession>,
    pending_deep_link: Option<PendingDeepLink>,
    history: WorldHistoryStore,
}

impl LobbyState {
    fn new(history_path: PathBuf, state_dir: PathBuf, https_fallback_base: String) -> Self {
        Self {
            keypair: Keypair::generate(),
            https_fallback_base,
            state_dir,
            session: None,
            pending_deep_link: None,
            history: WorldHistoryStore::load_or_empty(history_path),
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

    fn state_json(&self) -> JsonValue {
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

        obj(vec![
            (
                "identity_fingerprint",
                JsonValue::String(self.keypair.fingerprint()),
            ),
            ("session", session_val),
            ("invite", invite_val),
            ("pending_deep_link", pending_val),
            ("history", self.history.to_json()),
        ])
    }
}

struct CliOptions {
    port: u16,
    ipc_socket: PathBuf,
    history_file: PathBuf,
    state_dir: PathBuf,
    fallback_base: String,
    incoming_uri: Option<String>,
    register_uri_mode: bool,
}

fn parse_cli() -> CliOptions {
    let mut port: u16 = 7878;
    let mut ipc_socket = default_ipc_socket_path();
    let mut history_file = env::temp_dir().join("linkpoint-worlds-history.json");
    let mut state_dir: Option<PathBuf> = None;
    let mut fallback_base = DEFAULT_HTTPS_FALLBACK_BASE.to_string();
    let mut incoming_uri: Option<String> = None;
    let mut register_uri_mode = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "register-uri" => register_uri_mode = true,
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
            "--history-file" => {
                if let Some(p) = args.next() {
                    history_file = PathBuf::from(p);
                }
            }
            "--state-dir" => {
                if let Some(p) = args.next() {
                    state_dir = Some(PathBuf::from(p));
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

    let state_dir = state_dir.unwrap_or_else(|| {
        history_file
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("linkpoint-worlds-lobby-state")
    });

    CliOptions {
        port,
        ipc_socket,
        history_file,
        state_dir,
        fallback_base,
        incoming_uri,
        register_uri_mode,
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
        opts.history_file,
        opts.state_dir,
        opts.fallback_base,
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
    println!("Linkpoint Worlds Starter Lobby listening on http://{local_addr}");
    println!("IPC socket: {}", opts.ipc_socket.display());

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
                content_length = v.trim().parse().unwrap_or(0).min(65536);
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
            let payload = state.lock().unwrap().state_json().to_json_string();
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
            state.lock().unwrap().session = None;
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
        Ok(h) => h,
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

    guard.session = Some(ActiveSession::Hosting { host, invite });

    obj(vec![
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
    ])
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
    let guest_name = val
        .get("guest_name")
        .and_then(JsonValue::as_str)
        .unwrap_or("Explorer");

    perform_join(state, input, guest_name)
}

fn perform_join(state: &Arc<Mutex<LobbyState>>, input: &str, guest_name: &str) -> JsonValue {
    let doc = match join_world_from_input(input, guest_name) {
        Ok(d) => d,
        Err(e) => return api_err(&e.to_string()),
    };

    let cfg = doc.config.clone();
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
    let mut guard = state.lock().unwrap();
    if let Some(ActiveSession::Hosting { host, .. }) = &mut guard.session {
        host.set_locked(locked);
        obj(vec![
            ("ok", JsonValue::Bool(true)),
            ("locked", JsonValue::Bool(locked)),
        ])
    } else {
        api_err("No hosted world is active.")
    }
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
    let raw_uri = {
        let mut guard = state.lock().unwrap();
        match guard.pending_deep_link.take() {
            Some(p) => p.raw_uri,
            None => return api_err("No pending deep link to confirm."),
        }
    };
    perform_join(state, &raw_uri, "Explorer")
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
            dir.join("history.json"),
            dir.join("state"),
            DEFAULT_HTTPS_FALLBACK_BASE.to_string(),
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
