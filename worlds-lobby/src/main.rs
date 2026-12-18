//! `worlds-lobby`: Built-in Starter Lobby HTTP server, single-instance IPC launcher,
//! and OS `linkpoint://join` custom URI handler for Linkpoint Worlds.

use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use serde_json::{json, Value};
use std::env;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use worlds_core::history::{SavedWorldEntry, WorldHistoryStore};
use worlds_core::ipc::{default_ipc_socket_path, try_forward_uri, IpcServer};
use worlds_core::signed_invite::{
    parse_join_input, InvitePayload, JoinInput, DEFAULT_HTTPS_FALLBACK_BASE,
};
use worlds_core::transport::{join_world_from_input, WorldHost};
use worlds_core::world::{ManifoldKind, WorldConfig, WorldDoc, DEFAULT_WORLD_RADIUS_METERS};

const LOBBY_UI_HTML: &str = include_str!("ui.html");
const INVITE_FALLBACK_HTML: &str = include_str!("../../web/invite/index.html");

enum ActiveSession {
    Hosting {
        host: Box<WorldHost>,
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
    signing_key: SigningKey,
    https_fallback_base: String,
    session: Option<ActiveSession>,
    pending_deep_link: Option<PendingDeepLink>,
    history: WorldHistoryStore,
}

impl LobbyState {
    fn new(history_path: PathBuf, https_fallback_base: String) -> Self {
        Self {
            signing_key: SigningKey::generate(&mut OsRng),
            https_fallback_base,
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

    fn state_json(&self) -> Value {
        let (session_val, invite_val) = match &self.session {
            Some(ActiveSession::Hosting { host, invite }) => {
                let doc = host.current_doc();
                let s = json!({
                    "role": "host",
                    "world": doc.config.to_json(),
                    "guests": host.connected_guests(),
                });
                let inv = json!({
                    "custom_uri": invite.to_custom_uri(),
                    "https_url": invite.to_https_url(&self.https_fallback_base),
                    "raw_ticket": invite.ticket,
                });
                (s, inv)
            }
            Some(ActiveSession::Joined { doc, invite_uri }) => {
                let s = json!({
                    "role": "guest",
                    "world": doc.config.to_json(),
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
                "valid": p.error.is_none(),
                "preview": p.preview.as_ref().map(InvitePayload::to_preview_json),
                "error": p.error,
            }),
            None => Value::Null,
        };

        let fingerprint = hex::encode(&self.signing_key.verifying_key().as_bytes()[..8]);
        json!({
            "identity_fingerprint": fingerprint,
            "session": session_val,
            "invite": invite_val,
            "pending_deep_link": pending_val,
            "history": self.history.to_json(),
        })
    }
}

struct CliOptions {
    port: u16,
    ipc_socket: PathBuf,
    history_file: PathBuf,
    fallback_base: String,
    incoming_uri: Option<String>,
    register_uri_mode: bool,
}

fn parse_cli() -> CliOptions {
    let mut port: u16 = 7878;
    let mut ipc_socket = default_ipc_socket_path();
    let mut history_file = env::temp_dir().join("linkpoint-worlds-history.json");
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

    CliOptions {
        port,
        ipc_socket,
        history_file,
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
            let payload = state.lock().unwrap().state_json().to_string();
            send_http(&mut stream, 200, "application/json", &payload);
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
        ("POST", "/api/leave") => {
            state.lock().unwrap().session = None;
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
        _ => send_http(&mut stream, 404, "text/plain", "Not Found"),
    }
}

fn handle_api_host(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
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

    let mut guard = state.lock().unwrap();
    let owner_pubkey = guard.signing_key.verifying_key().to_bytes();
    let cfg = match WorldConfig::new_random(name, manifold, radius, owner_pubkey) {
        Ok(c) => c,
        Err(e) => return api_err(&e.to_string()),
    };

    let host = match WorldHost::start(guard.signing_key.clone(), cfg.clone(), "127.0.0.1:0") {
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

    guard.session = Some(ActiveSession::Hosting {
        host: Box::new(host),
        invite,
    });

    json!({
        "ok": true,
        "world": cfg.to_json(),
        "invite": {
            "custom_uri": custom_uri,
            "https_url": https_url,
            "raw_ticket": raw_ticket,
        },
    })
}

fn handle_api_preview(body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let input = val.get("input").and_then(Value::as_str).unwrap_or("");
    match parse_join_input(input) {
        Ok(JoinInput::Invite(invite)) => json!({
            "ok": true,
            "kind": "invite",
            "preview": invite.to_preview_json(),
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
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let input = val.get("input").and_then(Value::as_str).unwrap_or("");
    let guest_name = val
        .get("guest_name")
        .and_then(Value::as_str)
        .unwrap_or("Explorer");

    perform_join(state, input, guest_name)
}

fn perform_join(state: &Arc<Mutex<LobbyState>>, input: &str, guest_name: &str) -> Value {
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

    json!({
        "ok": true,
        "world": cfg.to_json(),
    })
}

fn handle_api_rotate_topic(state: &Arc<Mutex<LobbyState>>) -> Value {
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
        json!({
            "ok": true,
            "topic_fingerprint": cfg.topic_fingerprint(),
            "https_url": https_url,
            "custom_uri": custom_uri,
        })
    } else {
        api_err("No hosted world is active.")
    }
}

fn handle_api_lock(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
    };
    let locked = val.get("locked").and_then(Value::as_bool).unwrap_or(true);
    let mut guard = state.lock().unwrap();
    if let Some(ActiveSession::Hosting { host, .. }) = &mut guard.session {
        host.set_locked(locked);
        json!({
            "ok": true,
            "locked": locked,
        })
    } else {
        api_err("No hosted world is active.")
    }
}

fn handle_api_bookmark(state: &Arc<Mutex<LobbyState>>, body: &str) -> Value {
    let val: Value = match serde_json::from_str(body) {
        Ok(v) => v,
        Err(e) => return api_err(&format!("Invalid JSON: {e}")),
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
    let raw_uri = {
        let mut guard = state.lock().unwrap();
        match guard.pending_deep_link.take() {
            Some(p) => p.raw_uri,
            None => return api_err("No pending deep link to confirm."),
        }
    };
    perform_join(state, &raw_uri, "Explorer")
}

fn api_err(message: &str) -> Value {
    json!({
        "ok": false,
        "error": message,
    })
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
