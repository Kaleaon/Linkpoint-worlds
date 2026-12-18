use std::str::FromStr;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use iroh::endpoint::presets;
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use planet_mvp::{run_authorized_session, SessionCommand, ALPN};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use worlds_core::AuthorizedWorldCrdt;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    match args.get(1).map(|s| s.as_str()) {
        Some("host") => run_host().await,
        Some("join") => {
            let ticket_str = args.get(2).expect("Usage: planet-mvp join <ticket>");
            run_join(ticket_str).await
        }
        _ => {
            eprintln!("Usage:\n  planet-mvp host\n  planet-mvp join <ticket>");
            Ok(())
        }
    }
}

async fn run_host() -> Result<()> {
    let secret = SecretKey::generate();
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret.clone())
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;

    endpoint.online().await;
    let ticket = EndpointTicket::new(endpoint.addr());
    println!("Hosting planet! Share this ticket:\n\n{ticket}\n");

    let world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_host(secret, 42, 50.0)?));

    let incoming = endpoint.accept().await.expect("endpoint closed");
    let conn = incoming.await?;
    let remote_id = conn.remote_id();
    println!("Peer connected: {remote_id} (default role: Visitor)");
    println!("Commands: promote | revoke | checkpoint <name> | restore <name> | spawn | quit");

    let (send, recv) = conn.accept_bi().await?;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    spawn_stdin_commands(cmd_tx, Some(remote_id));

    run_authorized_session(world, conn, send, recv, cmd_rx, None).await
}

async fn run_join(ticket_str: &str) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str)?;
    let host_id = ticket.endpoint_addr().id;
    let secret = SecretKey::generate();
    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret.clone())
        .bind()
        .await?;

    let conn = endpoint
        .connect(ticket.endpoint_addr().clone(), ALPN)
        .await?;
    println!("Connected to host: {host_id}");
    println!("Commands: spawn | voxel | quit");

    let world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_joiner(
        secret, host_id,
    )?));
    let (send, recv) = conn.open_bi().await?;
    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    spawn_stdin_commands(cmd_tx, None);

    run_authorized_session(world, conn, send, recv, cmd_rx, None).await
}

fn spawn_stdin_commands(
    cmd_tx: mpsc::UnboundedSender<SessionCommand>,
    default_peer: Option<EndpointId>,
) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.first().copied() {
                Some("promote") => {
                    let peer = parts
                        .get(1)
                        .and_then(|s| EndpointId::from_str(s).ok())
                        .or(default_peer);
                    if let Some(peer_id) = peer {
                        let _ = cmd_tx.send(SessionCommand::PromoteBuilder {
                            peer_id,
                            ttl_secs: 3600,
                        });
                    }
                }
                Some("revoke") => {
                    let peer = parts
                        .get(1)
                        .and_then(|s| EndpointId::from_str(s).ok())
                        .or(default_peer);
                    if let Some(peer_id) = peer {
                        let _ = cmd_tx.send(SessionCommand::RevokeBuilder { peer_id });
                    }
                }
                Some("checkpoint") => {
                    let name = parts.get(1).copied().unwrap_or("auto").to_string();
                    let _ = cmd_tx.send(SessionCommand::SaveCheckpoint { name });
                }
                Some("restore") => {
                    let name = parts.get(1).copied().unwrap_or("auto").to_string();
                    let _ = cmd_tx.send(SessionCommand::RestoreCheckpoint { name });
                }
                Some("spawn") => {
                    let _ = cmd_tx.send(SessionCommand::SpawnObject {
                        asset_hash: "blake3:demo_cube".to_string(),
                        pos: [0.0, 50.0, 0.0],
                        rot: [0.0, 0.0, 0.0, 1.0],
                        scale: [1.0, 1.0, 1.0],
                    });
                }
                Some("voxel") => {
                    let _ = cmd_tx.send(SessionCommand::SetVoxel {
                        chunk: [0, 0, 0],
                        local: [1, 2, 3],
                        material: 1,
                        density: 255,
                    });
                }
                Some("quit") => {
                    let _ = cmd_tx.send(SessionCommand::Shutdown);
                    break;
                }
                _ => {}
            }
        }
    });
}
