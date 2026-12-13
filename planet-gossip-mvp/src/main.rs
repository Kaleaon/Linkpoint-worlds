use std::str::FromStr;
use std::sync::Arc;

use anyhow::Result;
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::presets;
use iroh::Endpoint;
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use planet_gossip_mvp::{
    init_host_doc, run_planet_swarm, spawn_gossip_and_router, SwarmConfig, SwarmMetrics,
};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    let memory_lookup = MemoryLookup::new();
    let endpoint = Endpoint::builder(presets::N0)
        .address_lookup(memory_lookup.clone())
        .bind()
        .await?;
    let config = SwarmConfig::default();
    let metrics = Arc::new(SwarmMetrics::default());

    let (role, doc, bootstrap_peers) = match args.get(1).map(|s| s.as_str()) {
        Some("host") => {
            let doc = init_host_doc()?;
            ("host", doc, vec![])
        }
        Some("join") => {
            let ticket_str = args.get(2).expect("Usage: cargo run -- join <ticket>");
            let ticket = EndpointTicket::from_str(ticket_str)?;
            let peer_addr = ticket.endpoint_addr().clone();
            let peer_id = peer_addr.id;
            memory_lookup.add_endpoint_info(peer_addr);
            println!("Joining planet via bootstrap peer: {peer_id}");
            ("joiner", Arc::new(LoroDoc::new()), vec![peer_id])
        }
        _ => {
            eprintln!("Usage:\n  cargo run -- host\n  cargo run -- join <ticket>");
            return Ok(());
        }
    };

    let (gossip, router) = spawn_gossip_and_router(
        endpoint.clone(),
        Arc::clone(&doc),
        &config,
        Arc::clone(&metrics),
    );

    endpoint.online().await;
    if role == "host" {
        let ticket = EndpointTicket::new(endpoint.addr());
        println!("Hosting planet! Share this ticket with 8+ players:\n\n{ticket}\n");
    }

    let (sender, receiver) = gossip
        .subscribe(config.topic, bootstrap_peers.clone())
        .await?
        .split();

    let shutdown = CancellationToken::new();
    run_planet_swarm(
        role,
        endpoint,
        bootstrap_peers,
        doc,
        sender,
        receiver,
        config,
        metrics,
        shutdown,
    )
    .await?;

    router.shutdown().await?;
    Ok(())
}
