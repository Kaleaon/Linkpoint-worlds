use std::str::FromStr;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId, SecretKey};
use iroh_gossip::Gossip;
use iroh_tickets::endpoint::EndpointTicket;
use planet_gossip_mvp::{run_authorized_planet_swarm, SwarmCommand, PLANET_TOPIC};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;
use worlds_core::AuthorizedWorldCrdt;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let secret = SecretKey::generate();
    let memory_lookup = MemoryLookup::new();

    let endpoint = Endpoint::builder(presets::N0)
        .secret_key(secret.clone())
        .address_lookup(memory_lookup.clone())
        .bind()
        .await?;
    let gossip = Gossip::builder().spawn(endpoint.clone());
    let router = Router::builder(endpoint.clone())
        .accept(iroh_gossip::ALPN, gossip.clone())
        .spawn();

    endpoint.online().await;

    let (world, bootstrap_peers) = match args.get(1).map(|s| s.as_str()) {
        Some("host") => {
            let world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_host(secret, 42, 50.0)?));
            let ticket = EndpointTicket::new(endpoint.addr());
            println!("Hosting planet! Share this ticket with 8+ players:\n\n{ticket}\n");
            println!(
                "Commands: promote <peer_id> | revoke <peer_id> | checkpoint <name> | restore <name> | spawn | quit"
            );
            (world, vec![])
        }
        Some("join") => {
            let ticket_str = args.get(2).expect("Usage: planet-gossip-mvp join <ticket>");
            let ticket = EndpointTicket::from_str(ticket_str)?;
            let host_id = ticket.endpoint_addr().id;
            memory_lookup.add_endpoint_info(ticket.endpoint_addr().clone());
            println!("Joining planet via host: {host_id}");
            println!("Commands: spawn | voxel | quit");
            let world = Arc::new(Mutex::new(AuthorizedWorldCrdt::new_joiner(
                secret, host_id,
            )?));
            (world, vec![host_id])
        }
        _ => {
            eprintln!("Usage:\n  planet-gossip-mvp host\n  planet-gossip-mvp join <ticket>");
            router.shutdown().await?;
            return Ok(());
        }
    };

    let (sender, receiver) = gossip
        .subscribe(PLANET_TOPIC, bootstrap_peers)
        .await?
        .split();

    let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let parts: Vec<&str> = line.split_whitespace().collect();
            match parts.first().copied() {
                Some("promote") => {
                    if let Some(peer_id) = parts.get(1).and_then(|s| EndpointId::from_str(s).ok()) {
                        let _ = cmd_tx.send(SwarmCommand::PromoteBuilder {
                            peer_id,
                            ttl_secs: 3600,
                        });
                    }
                }
                Some("revoke") => {
                    if let Some(peer_id) = parts.get(1).and_then(|s| EndpointId::from_str(s).ok()) {
                        let _ = cmd_tx.send(SwarmCommand::RevokeBuilder { peer_id });
                    }
                }
                Some("checkpoint") => {
                    let name = parts.get(1).copied().unwrap_or("auto").to_string();
                    let _ = cmd_tx.send(SwarmCommand::SaveCheckpoint { name });
                }
                Some("restore") => {
                    let name = parts.get(1).copied().unwrap_or("auto").to_string();
                    let _ = cmd_tx.send(SwarmCommand::RestoreCheckpoint { name });
                }
                Some("spawn") => {
                    let _ = cmd_tx.send(SwarmCommand::SpawnObject {
                        asset_hash: "blake3:demo_cube".to_string(),
                        pos: [0.0, 50.0, 0.0],
                        rot: [0.0, 0.0, 0.0, 1.0],
                        scale: [1.0, 1.0, 1.0],
                    });
                }
                Some("voxel") => {
                    let _ = cmd_tx.send(SwarmCommand::SetVoxel {
                        chunk: [0, 0, 0],
                        local: [1, 2, 3],
                        material: 1,
                        density: 255,
                    });
                }
                Some("quit") => {
                    let _ = cmd_tx.send(SwarmCommand::Shutdown);
                    break;
                }
                _ => {}
            }
        }
    });

    run_authorized_planet_swarm(world, sender, receiver, cmd_rx, None).await?;
    router.shutdown().await?;
    Ok(())
}
