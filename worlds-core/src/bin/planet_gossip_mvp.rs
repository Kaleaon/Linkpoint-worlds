use std::str::FromStr;
use std::sync::Arc;

use anyhow::{Context, Result};
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::{Endpoint, EndpointId};
use iroh_gossip::Gossip;
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use tokio_util::sync::CancellationToken;
use worlds_core::swarm::{run_planet_swarm_with_rejoin, SwarmConfig};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    let memory_lookup = MemoryLookup::new();
    let endpoint = Endpoint::builder(presets::N0)
        .address_lookup(memory_lookup.clone())
        .bind()
        .await?;
    let gossip = Gossip::builder().spawn(endpoint.clone());
    let router = Router::builder(endpoint.clone())
        .accept(iroh_gossip::ALPN, gossip.clone())
        .spawn();

    endpoint.online().await;
    let my_id = endpoint.id();
    let doc = Arc::new(LoroDoc::new());

    let (role, bootstrap_peers): (&'static str, Vec<EndpointId>) =
        match args.get(1).map(|s| s.as_str()) {
            Some("host") => {
                let world = doc.get_map("world");
                world.insert("seed", 42_i64)?;
                world.insert("radius", 50.0_f64)?;
                doc.commit();

                let ticket = EndpointTicket::new(endpoint.addr());
                println!("Hosting planet! Share this ticket with 8+ players:\n\n{ticket}\n");
                ("host", vec![])
            }
            Some("join") => {
                let ticket_args = &args[2..];
                if ticket_args.is_empty() {
                    eprintln!("Usage: cargo run --bin planet_gossip_mvp -- join <ticket1> [ticket2 ...]");
                    router.shutdown().await?;
                    return Ok(());
                }
                let mut peers = Vec::with_capacity(ticket_args.len());
                for ticket_str in ticket_args {
                    let ticket = EndpointTicket::from_str(ticket_str)
                        .with_context(|| format!("invalid bootstrap ticket: {ticket_str}"))?;
                    let addr = ticket.endpoint_addr().clone();
                    let peer_id = addr.id;
                    memory_lookup.add_endpoint_info(addr);
                    peers.push(peer_id);
                }
                println!("Joining planet via {} bootstrap peer(s): {peers:?}", peers.len());
                ("joiner", peers)
            }
            _ => {
                eprintln!(
                    "Usage:\n  cargo run --bin planet_gossip_mvp -- host\n  cargo run --bin planet_gossip_mvp -- join <ticket1> [ticket2 ...]"
                );
                router.shutdown().await?;
                return Ok(());
            }
        };

    let shutdown = CancellationToken::new();
    let ctrl_c = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        ctrl_c.cancel();
    });

    run_planet_swarm_with_rejoin(
        role,
        my_id,
        doc,
        gossip,
        bootstrap_peers,
        shutdown,
        None,
        SwarmConfig::default(),
    )
    .await?;

    router.shutdown().await?;
    Ok(())
}
