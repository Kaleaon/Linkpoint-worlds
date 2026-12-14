//! worlds-core CLI: `host [--local]`, `join <ticket> [--local] [--edit]`.
//! The scripted two-peer proof lives in tests/two_peer.rs (local relay on
//! fixed port 18806; this VM blocks direct localhost UDP).

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use worlds_core::manifold::Manifold;
use worlds_core::net::{bind_host, bind_local, host_once, join_once, ticket_for};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

fn seeded_world(owner: &str) -> WorldDoc {
    let world = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "My World", owner);
    world.spawn_object(
        None,
        "blake3:0000000000000000000000000000000000000000000000000000000000000000",
        [0.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        owner,
    );
    world
}

/// A guest's attempted edit: spawn an object in their own copy and export it.
fn guest_edit_diff() -> Vec<u8> {
    let guest = WorldDoc::new(
        PlanetParams::default(),
        Manifold::Sphere,
        "My World",
        "guest",
    );
    guest.spawn_object(
        None,
        "blake3:1111111111111111111111111111111111111111111111111111111111111111",
        [1.0, 65.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
        [1.0, 1.0, 1.0],
        "guest",
    );
    guest.export_snapshot()
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let local = args.iter().any(|a| a == "--local");
    let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = async {
        match args.get(1).map(|s| s.as_str()) {
            Some("host") => {
                let ep = if local { bind_local().await? } else { bind_host().await? };
                let owner = ep.id().to_string();
                println!("hosting world, owner {owner}");
                println!("ticket: {}", ticket_for(&ep));
                let world = Arc::new(Mutex::new(seeded_world(&owner)));
                let report = host_once(&ep, world, Duration::from_secs(120)).await?;
                println!("host report: {report:?}");
                ep.close().await;
                Ok(())
            }
            Some("join") => {
                let ticket = args.get(2).ok_or("usage: worlds-core join <ticket> [--local] [--edit]")?;
                let edit = if args.iter().any(|a| a == "--edit") {
                    Some(guest_edit_diff())
                } else {
                    None
                };
                let report = join_once(ticket, local, edit).await?;
                println!("join report: {report:?}");
                Ok(())
            }
            _ => {
                eprintln!("usage:\n  worlds-core host [--local]\n  worlds-core join <ticket> [--local] [--edit]");
                Ok(())
            }
        }
    }
    .await;
    if let Err(e) = result {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}
