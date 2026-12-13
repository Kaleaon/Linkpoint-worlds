use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use iroh::address_lookup::memory::MemoryLookup;
use iroh::endpoint::presets;
use iroh::protocol::Router;
use iroh::Endpoint;
use iroh_gossip::Gossip;
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use worlds_core::{
    start_planet_swarm, AdmittedPeers, AvatarFrame, SwarmRole, SyncConfig, SyncProtocolHandler,
    VoiceConfig, VoiceSession, WorldCrdt, PLANET_TOPIC, SYNC_ALPN, VOICE_SIGNAL_ALPN,
};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    let memory_lookup = MemoryLookup::new();
    let endpoint = Endpoint::builder(presets::N0)
        .address_lookup(memory_lookup.clone())
        .bind()
        .await?;

    let doc = Arc::new(LoroDoc::new());
    let sync_config = SyncConfig::default();
    let sync_handler = SyncProtocolHandler::new(Arc::clone(&doc), sync_config.clone());
    let admitted_peers = AdmittedPeers::new();
    let (voice_session, voice_handler) = VoiceSession::new(
        endpoint.clone(),
        admitted_peers.clone(),
        VoiceConfig::default(),
    );

    let gossip = Gossip::builder().spawn(endpoint.clone());
    let router = Router::builder(endpoint.clone())
        .accept(iroh_gossip::ALPN, gossip.clone())
        .accept(SYNC_ALPN, sync_handler)
        .accept(VOICE_SIGNAL_ALPN, voice_handler)
        .spawn();

    endpoint.online().await;
    let my_id = endpoint.id();

    let (role, bootstrap_peers) = match args.get(1).map(|s| s.as_str()) {
        Some("host") => {
            let world_crdt = WorldCrdt::new(42, 50.0);
            let snap = world_crdt.doc.export(loro::ExportMode::Snapshot)?;
            doc.import(&snap)?;

            let ticket = EndpointTicket::new(endpoint.addr());
            println!("Hosting planet! Share this ticket:\n\n{ticket}\n");
            (SwarmRole::Host, vec![])
        }
        Some("join") => {
            let ticket_str = args.get(2).expect("Usage: cargo run -- join <ticket>");
            let ticket = EndpointTicket::from_str(ticket_str)?;
            let peer_addr = ticket.endpoint_addr().clone();
            let peer_id = peer_addr.id;
            memory_lookup.add_endpoint_info(peer_addr);
            voice_session.admit_peer(peer_id);
            println!("Joining planet via bootstrap peer: {peer_id}");
            (SwarmRole::Joiner, vec![peer_id])
        }
        _ => {
            eprintln!("Usage:\n  cargo run -- host\n  cargo run -- join <ticket>");
            router.shutdown().await?;
            return Ok(());
        }
    };

    let swarm = start_planet_swarm(
        role,
        endpoint.clone(),
        &gossip,
        PLANET_TOPIC,
        bootstrap_peers,
        Arc::clone(&doc),
        sync_config,
    )
    .await?;

    if let Some(sync_res) = &swarm.sync_result {
        println!(
            "Synced {}B from peer {} in {} attempt(s) (buffered diffs drained: {})",
            sync_res.payload.len(),
            sync_res.peer,
            sync_res.attempts,
            swarm.metrics.buffered_diffs_drained(),
        );
    } else {
        println!("Swarm host ready as {my_id}");
    }

    let avatar_sender = swarm.sender.clone();
    let avatar_out_task = tokio::spawn(async move {
        let mut tick = 1_u32;
        let mut interval = tokio::time::interval(Duration::from_millis(66));
        loop {
            interval.tick().await;
            let angle = tick as f32 * 0.05;
            let frame = AvatarFrame {
                origin: my_id,
                pos: [angle.cos() * 50.0, angle.sin() * 50.0, 0.0],
                rot: [0.0, 0.0, 0.0, 1.0],
                tick,
            };
            let _ = avatar_sender.broadcast(frame.encode()).await;
            tick += 1;
        }
    });

    tokio::signal::ctrl_c().await?;
    avatar_out_task.abort();
    swarm.abort();
    router.shutdown().await?;
    Ok(())
}
