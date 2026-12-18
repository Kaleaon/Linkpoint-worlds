use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command};
use std::thread;
use std::time::Duration;
use worlds_core::transport::WorldHost;
use worlds_core::world::{ManifoldKind, WorldConfig};

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn http_request(port: u16, method: &str, path: &str, body: Option<&str>) -> String {
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let req = match body {
        Some(b) => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        ),
        None => format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
        ),
    };
    stream.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    stream.read_to_string(&mut resp).unwrap();
    resp.split_once("\r\n\r\n")
        .map(|(_, b)| b.to_string())
        .unwrap_or(resp)
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn end_to_end_lobby_host_join_and_single_instance_ipc() {
    let bin = env!("CARGO_BIN_EXE_worlds-lobby");
    let port = free_port();
    let id = rand::random::<u64>();
    let state_dir = std::env::temp_dir().join(format!("lp_e2e_state_{id}"));
    let sock = std::env::temp_dir().join(format!("lp_e2e_ipc_{id}.sock"));
    let hist = std::env::temp_dir().join(format!("lp_e2e_hist_{id}.json"));

    let child = Command::new(bin)
        .args([
            "--port",
            &port.to_string(),
            "--state-dir",
            state_dir.to_str().unwrap(),
            "--ipc-socket",
            sock.to_str().unwrap(),
            "--history-file",
            hist.to_str().unwrap(),
            "--local-social",
            "--no-launch-client",
        ])
        .spawn()
        .expect("failed to launch worlds-lobby");
    let _guard = ChildGuard(child);

    // Wait for HTTP server to come up
    let mut server_ready = false;
    for _ in 0..100 {
        if TcpStream::connect(format!("127.0.0.1:{port}")).is_ok() {
            server_ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(
        server_ready,
        "worlds-lobby HTTP server did not start in time"
    );

    // 1. Host a new Ring World via the Starter Lobby API
    let host_resp = http_request(
        port,
        "POST",
        "/api/host",
        Some(r#"{"world_name":"Helios Ring","manifold":"ring","radius":96}"#),
    );
    let host_json: Value = serde_json::from_str(&host_resp).unwrap();
    assert_eq!(host_json.get("ok").and_then(Value::as_bool), Some(true));
    let https_url = host_json
        .get("invite")
        .and_then(|i| i.get("https_url"))
        .and_then(Value::as_str)
        .unwrap()
        .to_string();
    assert!(https_url.contains('#'));

    // 2. Start a second remote world host and send its linkpoint:// URI via single-instance IPC
    let remote_kp = SigningKey::generate(&mut OsRng);
    let remote_pubkey = remote_kp.verifying_key().to_bytes();
    let remote_cfg =
        WorldConfig::new_random("Nebula Sphere", ManifoldKind::Sphere, 48.0, remote_pubkey)
            .unwrap();
    let remote_host = WorldHost::start(remote_kp, remote_cfg, "127.0.0.1:0").unwrap();
    let remote_uri = remote_host.create_invite(Some(3600)).to_custom_uri();

    // Launch a second worlds-lobby process with the linkpoint:// URI — it must forward via IPC and exit 0
    let ipc_out = Command::new(bin)
        .args(["--ipc-socket", sock.to_str().unwrap(), &remote_uri])
        .output()
        .expect("failed to invoke secondary worlds-lobby");
    assert!(ipc_out.status.success());

    // Poll /api/state until pending_deep_link appears
    let mut found_pending = false;
    for _ in 0..20 {
        let state_str = http_request(port, "GET", "/api/state", None);
        let state_json: Value = serde_json::from_str(&state_str).unwrap();
        if let Some(pdl) = state_json.get("pending_deep_link") {
            if pdl.get("valid").and_then(Value::as_bool) == Some(true) {
                assert_eq!(
                    pdl.get("preview")
                        .and_then(|p| p.get("world_name"))
                        .and_then(Value::as_str),
                    Some("Nebula Sphere")
                );
                found_pending = true;
                break;
            }
        }
        thread::sleep(Duration::from_millis(50));
    }
    assert!(found_pending, "pending_deep_link was not queued via IPC");

    // 3. Confirm the deep link switch in the running instance
    let confirm_resp = http_request(port, "POST", "/api/ipc/confirm", Some("{}"));
    let confirm_json: Value = serde_json::from_str(&confirm_resp).unwrap();
    assert_eq!(confirm_json.get("ok").and_then(Value::as_bool), Some(true));
    assert_eq!(
        confirm_json
            .get("world")
            .and_then(|w| w.get("world_name"))
            .and_then(Value::as_str),
        Some("Nebula Sphere")
    );

    drop(_guard);
    let _ = std::fs::remove_dir_all(&state_dir);
    let _ = std::fs::remove_file(&hist);
    let _ = std::fs::remove_file(&sock);
}
