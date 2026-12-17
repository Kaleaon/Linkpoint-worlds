//! Single-instance IPC so clicking a `linkpoint://join` link while the client
//! is already running forwards the URI to the existing process instead of
//! spawning a second window.

use crate::json::{self, obj, JsonValue};
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(any(not(unix), test))]
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::Duration;

#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};

pub const MAX_IPC_LINE_BYTES: usize = 8192;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpcCommand {
    OpenUri(String),
    Ping,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcResponse {
    pub accepted: bool,
    pub message: String,
}

pub fn default_ipc_socket_path() -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("linkpoint-worlds-lobby.sock")
}

fn send_ipc_uri_request<S: Read + Write>(stream: &mut S, uri: &str) -> io::Result<IpcResponse> {
    let payload = obj(vec![
        ("cmd", JsonValue::String("open_uri".into())),
        ("uri", JsonValue::String(uri.to_string())),
    ])
    .to_json_string();
    writeln!(stream, "{payload}")?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    if line.trim().is_empty() {
        return Ok(IpcResponse {
            accepted: true,
            message: "Forwarded to running instance.".into(),
        });
    }
    let val =
        json::parse(line.trim()).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    Ok(IpcResponse {
        accepted: val
            .get("accepted")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false),
        message: val
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or("Forwarded")
            .to_string(),
    })
}

/// Attempts to forward a `linkpoint://join` URI to an already-running instance.
/// Returns `Ok(Some(resp))` if a running instance accepted it, or `Ok(None)` if
/// no running instance is listening.
#[cfg(unix)]
pub fn try_forward_uri(socket_path: &Path, uri: &str) -> io::Result<Option<IpcResponse>> {
    let mut stream = match UnixStream::connect(socket_path) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    send_ipc_uri_request(&mut stream, uri).map(Some)
}

/// Attempts to forward a `linkpoint://join` URI to an already-running instance
/// on non-Unix platforms (such as Windows) using a loopback TCP endpoint file.
#[cfg(not(unix))]
pub fn try_forward_uri(socket_path: &Path, uri: &str) -> io::Result<Option<IpcResponse>> {
    try_forward_uri_tcp(socket_path, uri)
}

#[cfg(any(not(unix), test))]
fn try_forward_uri_tcp(socket_path: &Path, uri: &str) -> io::Result<Option<IpcResponse>> {
    let content = match std::fs::read_to_string(socket_path) {
        Ok(s) => s,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let addr = match content.trim().parse::<SocketAddr>() {
        Ok(a) if a.ip().is_loopback() => a,
        _ => return Ok(None),
    };
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(s) => s,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::AddrNotAvailable
            ) =>
        {
            return Ok(None);
        }
        Err(e) => return Err(e),
    };
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    stream.set_write_timeout(Some(Duration::from_secs(3)))?;
    send_ipc_uri_request(&mut stream, uri).map(Some)
}

/// Single-instance IPC listener that receives `OpenUri` commands from secondary invocations.
pub struct IpcServer {
    socket_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl IpcServer {
    #[cfg(unix)]
    pub fn start(socket_path: impl AsRef<Path>) -> io::Result<(Self, mpsc::Receiver<String>)> {
        let path = socket_path.as_ref().to_path_buf();
        if path.exists() {
            // Remove stale socket file if nothing is listening
            if UnixStream::connect(&path).is_err() {
                let _ = std::fs::remove_file(&path);
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another Linkpoint Worlds instance is already running",
                ));
            }
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let listener = UnixListener::bind(&path)?;
        listener.set_nonblocking(true)?;

        let (tx, rx) = mpsc::channel::<String>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);

        let handle = thread::spawn(move || {
            while !shutdown_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => serve_ipc_unix_stream(stream, &tx),
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok((
            Self {
                socket_path: path,
                shutdown,
                handle: Some(handle),
            },
            rx,
        ))
    }

    #[cfg(not(unix))]
    pub fn start(socket_path: impl AsRef<Path>) -> io::Result<(Self, mpsc::Receiver<String>)> {
        Self::start_tcp(socket_path)
    }

    #[cfg(any(not(unix), test))]
    fn start_tcp(socket_path: impl AsRef<Path>) -> io::Result<(Self, mpsc::Receiver<String>)> {
        let path = socket_path.as_ref().to_path_buf();
        if path.exists() {
            let live_instance = std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| s.trim().parse::<SocketAddr>().ok())
                .filter(|addr| addr.ip().is_loopback())
                .is_some_and(|addr| {
                    TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_ok()
                });
            if live_instance {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "another Linkpoint Worlds instance is already running",
                ));
            }
            let _ = std::fs::remove_file(&path);
        }
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let local_addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        std::fs::write(&path, local_addr.to_string())?;

        let (tx, rx) = mpsc::channel::<String>();
        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_clone = Arc::clone(&shutdown);

        let handle = thread::spawn(move || {
            while !shutdown_clone.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => serve_ipc_tcp_stream(stream, &tx),
                    Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => break,
                }
            }
        });

        Ok((
            Self {
                socket_path: path,
                shutdown,
                handle: Some(handle),
            },
            rx,
        ))
    }
}

#[cfg(unix)]
fn serve_ipc_unix_stream(mut stream: UnixStream, tx: &mpsc::Sender<String>) {
    // On macOS/BSD, accept() inherits O_NONBLOCK from a non-blocking listener.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let resp = handle_ipc_connection(&mut stream, tx);
    write_ipc_response(&mut stream, resp);
}

#[cfg(any(not(unix), test))]
fn serve_ipc_tcp_stream(mut stream: TcpStream, tx: &mpsc::Sender<String>) {
    // On macOS/BSD and Windows, accept() inherits non-blocking mode from the listener.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    let resp = handle_ipc_connection(&mut stream, tx);
    write_ipc_response(&mut stream, resp);
}

fn write_ipc_response<S: Write>(stream: &mut S, resp: IpcResponse) {
    let resp_json = obj(vec![
        ("accepted", JsonValue::Bool(resp.accepted)),
        ("message", JsonValue::String(resp.message)),
    ])
    .to_json_string();
    let _ = writeln!(stream, "{resp_json}");
    let _ = stream.flush();
}

fn handle_ipc_connection<S: Read>(stream: &mut S, tx: &mpsc::Sender<String>) -> IpcResponse {
    let mut line = String::new();
    let read_res = {
        let mut reader = BufReader::new(stream);
        reader.read_line(&mut line)
    };
    match read_res {
        Ok(0) => {
            return IpcResponse {
                accepted: false,
                message: "Empty IPC message.".into(),
            }
        }
        Ok(n) if n > MAX_IPC_LINE_BYTES => {
            return IpcResponse {
                accepted: false,
                message: "IPC payload too large.".into(),
            }
        }
        Err(_) => {
            return IpcResponse {
                accepted: false,
                message: "Failed to read IPC message.".into(),
            }
        }
        Ok(_) => {}
    }

    let parsed = match json::parse(line.trim()) {
        Ok(v) => v,
        Err(_) => {
            return IpcResponse {
                accepted: false,
                message: "Malformed IPC JSON.".into(),
            }
        }
    };

    match parsed.get("cmd").and_then(JsonValue::as_str) {
        Some("open_uri") => {
            if let Some(uri) = parsed.get("uri").and_then(JsonValue::as_str) {
                let _ = tx.send(uri.to_string());
                IpcResponse {
                    accepted: true,
                    message: "Queued invite link in running Linkpoint Worlds lobby.".into(),
                }
            } else {
                IpcResponse {
                    accepted: false,
                    message: "Missing 'uri' field.".into(),
                }
            }
        }
        Some("ping") => IpcResponse {
            accepted: true,
            message: "pong".into(),
        },
        _ => IpcResponse {
            accepted: false,
            message: "Unknown IPC command.".into(),
        },
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forwards_deep_link_to_running_instance() {
        let sock = std::env::temp_dir().join(format!(
            "lp_worlds_ipc_test_{}.sock",
            crate::crypto::random_u64()
        ));
        assert!(try_forward_uri(&sock, "linkpoint://join#test")
            .unwrap()
            .is_none());

        let (_server, rx) = IpcServer::start(&sock).unwrap();
        let resp = try_forward_uri(&sock, "linkpoint://join#payload123")
            .unwrap()
            .expect("running instance should accept");
        assert!(resp.accepted);

        let received = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received, "linkpoint://join#payload123");
    }

    #[test]
    fn forwards_deep_link_via_tcp_ipc() {
        let endpoint = std::env::temp_dir().join(format!(
            "lp_worlds_ipc_tcp_test_{}.sock",
            crate::crypto::random_u64()
        ));
        assert!(try_forward_uri_tcp(&endpoint, "linkpoint://join#test")
            .unwrap()
            .is_none());

        // Stale endpoint file should be cleaned up and replaced cleanly
        std::fs::write(&endpoint, "127.0.0.1:1").unwrap();
        assert!(try_forward_uri_tcp(&endpoint, "linkpoint://join#stale")
            .unwrap()
            .is_none());

        let (_server, rx) = IpcServer::start_tcp(&endpoint).unwrap();
        assert_eq!(
            IpcServer::start_tcp(&endpoint).err().map(|e| e.kind()),
            Some(io::ErrorKind::AddrInUse)
        );

        let resp = try_forward_uri_tcp(&endpoint, "linkpoint://join#payload_tcp")
            .unwrap()
            .expect("running TCP IPC instance should accept");
        assert!(resp.accepted);

        let received = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert_eq!(received, "linkpoint://join#payload_tcp");
    }

    #[test]
    fn accepted_nonblocking_tcp_stream_waits_for_delayed_client_write() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = mpsc::channel::<String>();

        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            thread::sleep(Duration::from_millis(40));
            send_ipc_uri_request(&mut stream, "linkpoint://join#delayed_tcp").unwrap()
        });

        let (server_stream, _) = listener.accept().unwrap();
        // Simulate macOS/BSD and Windows inheriting non-blocking mode from the listener.
        server_stream.set_nonblocking(true).unwrap();
        serve_ipc_tcp_stream(server_stream, &tx);

        let resp = client.join().unwrap();
        assert!(resp.accepted, "unexpected IPC rejection: {}", resp.message);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "linkpoint://join#delayed_tcp"
        );
    }

    #[cfg(unix)]
    #[test]
    fn accepted_nonblocking_unix_stream_waits_for_delayed_client_write() {
        let sock = std::env::temp_dir().join(format!(
            "lp_worlds_ipc_nb_test_{}.sock",
            crate::crypto::random_u64()
        ));
        let listener = UnixListener::bind(&sock).unwrap();
        let (tx, rx) = mpsc::channel::<String>();
        let sock_client = sock.clone();

        let client = thread::spawn(move || {
            let mut stream = UnixStream::connect(&sock_client).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            thread::sleep(Duration::from_millis(40));
            send_ipc_uri_request(&mut stream, "linkpoint://join#delayed_unix").unwrap()
        });

        let (server_stream, _) = listener.accept().unwrap();
        // Simulate macOS/BSD inheriting O_NONBLOCK from a non-blocking UnixListener.
        server_stream.set_nonblocking(true).unwrap();
        serve_ipc_unix_stream(server_stream, &tx);

        let resp = client.join().unwrap();
        let _ = std::fs::remove_file(&sock);
        assert!(resp.accepted, "unexpected IPC rejection: {}", resp.message);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(2)).unwrap(),
            "linkpoint://join#delayed_unix"
        );
    }
}
