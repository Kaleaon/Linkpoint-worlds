//! worlds-core CLI: `host [--local] [--state <dir>] [--name <display>]
//! [--grant <endpoint-id>]`, `join <ticket> [--local] [--edit]
//! [--state <dir>] [--name <display>]`.
//!
//! Identity and world state persist in the state dir (default
//! `~/.linkpoint-worlds`): the same keypair, world document, and editor
//! grants survive restarts, and a rejoin syncs by delta. The identity is
//! federated-only — never an SL/OpenSim credential (TPV isolation).
//! The scripted proofs live in tests/two_peer.rs and tests/b2_core.rs
//! (local relay on fixed ports 18806/18807; this VM blocks direct
//! localhost UDP).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Mutex;
use worlds_core::acl::current_unix_secs;
use worlds_core::crdt::{CheckpointStore, DEFAULT_MAX_AUTO_CHECKPOINTS};
use worlds_core::identity::{
    default_state_dir, load_guest_world, load_hosted_world, save_guest_world, save_hosted_world,
    Identity,
};
use worlds_core::manifold::Manifold;
use worlds_core::net::{
    bind_host_with_key, bind_local_join_with_key, bind_local_with_key, ticket_for, HostSession,
    PeerSession, MAX_PEERS,
};
use worlds_core::packet::{flags, AvatarPacket};
use worlds_core::terrain::PlanetParams;
use worlds_core::world_doc::WorldDoc;

fn seeded_world(owner: &str) -> WorldDoc {
    let world = WorldDoc::new(PlanetParams::default(), Manifold::Sphere, "My World", owner);
    world
        .spawn_object(
            None,
            "blake3:0000000000000000000000000000000000000000000000000000000000000000",
            [0.0, 65.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
            owner,
        )
        .expect("seeded object has finite transform");
    world
}

fn arg_value(args: &[String], flag: &str) -> Option<String> {
    args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone())
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let local = args.iter().any(|a| a == "--local");
    let state_dir = arg_value(&args, "--state")
        .map(PathBuf::from)
        .unwrap_or_else(default_state_dir);
    let display_name = arg_value(&args, "--name");
    let result: Result<(), Box<dyn std::error::Error + Send + Sync>> = async {
        match args.get(1).map(|s| s.as_str()) {
            Some("host") => {
                let identity = Identity::load_or_create(&state_dir, display_name.as_deref())?;
                let ep = if local {
                    bind_local_with_key(Some(identity.secret_key())).await?
                } else {
                    bind_host_with_key(Some(identity.secret_key())).await?
                };
                let owner = identity.id();
                let mut world = match load_hosted_world(&state_dir)? {
                    Some(world) => world,
                    None => seeded_world(&owner),
                };
                if let Some(editor) = arg_value(&args, "--grant") {
                    world.grant_editor(&editor);
                }
                world.set_profile_name(&owner, &identity.display_name);
                save_hosted_world(&state_dir, &world)?;
                let checkpoints =
                    CheckpointStore::open(&state_dir, DEFAULT_MAX_AUTO_CHECKPOINTS)?;
                let cp_count = checkpoints.list().len();
                println!("hosting world as {} ({owner})", identity.display_name);
                if cp_count > 0 {
                    println!("loaded {cp_count} persisted checkpoint(s) from {}", state_dir.display());
                }
                println!("ticket: {}", ticket_for(&ep));
                let world = Arc::new(Mutex::new(world));
                let save_dir = state_dir.clone();
                let on_change = Arc::new(move |w: &WorldDoc| {
                    if let Err(e) = save_hosted_world(&save_dir, w) {
                        eprintln!("warning: could not persist world: {e}");
                    }
                });
                let host = HostSession::start(ep, world.clone(), MAX_PEERS, Some(on_change));
                println!("accepting up to {MAX_PEERS} peers; Ctrl-C to stop");
                tokio::signal::ctrl_c().await?;
                {
                    let w = world.lock().await;
                    save_hosted_world(&state_dir, &w)?;
                }
                host.shutdown().await;
                println!("world persisted to {}", state_dir.display());
                Ok(())
            }
            Some("join") => {
                let ticket = args
                    .get(2)
                    .ok_or("usage: worlds-host join <ticket> [--local] [--edit] [--state <dir>] [--name <display>]")?;
                let identity = Identity::load_or_create(&state_dir, display_name.as_deref())?;
                let ep = if local {
                    bind_local_join_with_key(Some(identity.secret_key())).await?
                } else {
                    bind_host_with_key(Some(identity.secret_key())).await?
                };
                let doc = load_guest_world(&state_dir)?
                    .unwrap_or_else(|| WorldDoc::from_doc(loro::LoroDoc::new()));
                let session = PeerSession::join(
                    &ep,
                    ticket,
                    doc,
                    Some(&identity.display_name),
                )
                .await?;
                println!(
                    "joined {} as {} ({}; {} entities)",
                    session.host,
                    identity.display_name,
                    if session.delta { "delta sync" } else { "snapshot sync" },
                    session.snapshot_entities
                );
                for tick in 1..=30u32 {
                    let angle = tick as f32 * 0.05;
                    let _ = session.send_avatar(&AvatarPacket {
                        pos: [angle.cos() * 64.0, angle.sin() * 64.0, 0.0],
                        rot: [0.0, 0.0, 0.0, 1.0],
                        vel: [0.0, 6.0, 0.0],
                        tick,
                        flags: flags::GROUNDED,
                    });
                    tokio::time::sleep(Duration::from_millis(33)).await;
                }
                if args.iter().any(|a| a == "--edit") {
                    let diff = {
                        let d = session.doc.lock().await;
                        d.spawn_object(
                            None,
                            "blake3:1111111111111111111111111111111111111111111111111111111111111111",
                            [1.0, 65.0, 0.0],
                            [0.0, 0.0, 0.0, 1.0],
                            [1.0, 1.0, 1.0],
                            &identity.id(),
                        )?;
                        d.export_snapshot()
                    };
                    let verdict = session.send_diff(&diff).await?;
                    println!("edit verdict: {verdict}");
                }
                {
                    let d = session.doc.lock().await;
                    save_guest_world(&state_dir, &d)?;
                }
                session.close().await;
                ep.close().await;
                Ok(())
            }
            Some("checkpoint") => {
                let max_auto = arg_value(&args, "--max-auto")
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(DEFAULT_MAX_AUTO_CHECKPOINTS);
                match args.get(2).map(|s| s.as_str()) {
                    Some("save") => {
                        let world = load_hosted_world(&state_dir)?
                            .ok_or_else(|| format!("no hosted world found in {}", state_dir.display()))?;
                        let mut store = CheckpointStore::open(&state_dir, max_auto)?;
                        let now = current_unix_secs();
                        let explicit_name = args
                            .get(3)
                            .filter(|arg| !arg.starts_with("--"))
                            .cloned();
                        let snapshot = world.export_snapshot();
                        let meta = match explicit_name {
                            Some(name) => store.save_persisted(name, 1, now, snapshot, false)?,
                            None => store.save_automatic(1, now, snapshot)?,
                        };
                        let kind = if meta.automatic { "auto" } else { "manual" };
                        println!(
                            "saved {kind} checkpoint '{}' ({} bytes) in {}",
                            meta.name,
                            meta.snapshot_bytes_len,
                            state_dir.display()
                        );
                        Ok(())
                    }
                    Some("list") => {
                        let store = CheckpointStore::open(&state_dir, max_auto)?;
                        let items = store.list();
                        if items.is_empty() {
                            println!("no checkpoints saved in {}", state_dir.display());
                        } else {
                            for meta in items {
                                let kind = if meta.automatic { "auto" } else { "manual" };
                                println!(
                                    "{}\t{}\tcreated={}\tepoch={}\tbytes={}",
                                    meta.name,
                                    kind,
                                    meta.created_at_unix_secs,
                                    meta.acl_epoch,
                                    meta.snapshot_bytes_len
                                );
                            }
                        }
                        Ok(())
                    }
                    Some("restore") => {
                        let name = args
                            .get(3)
                            .filter(|arg| !arg.starts_with("--"))
                            .ok_or("usage: worlds-host checkpoint restore <name> [--state <dir>]")?;
                        let store = CheckpointStore::open(&state_dir, max_auto)?;
                        let snapshot = store
                            .get(name)
                            .ok_or_else(|| format!("checkpoint '{name}' not found"))?;
                        let mut world = load_hosted_world(&state_dir)?
                            .unwrap_or_else(|| WorldDoc::from_doc(loro::LoroDoc::new()));
                        world.replace_from_checkpoint_snapshot(snapshot)?;
                        save_hosted_world(&state_dir, &world)?;
                        println!(
                            "restored checkpoint '{}' ({} entities; {} editor grant(s) preserved)",
                            name,
                            world.scene_entity_count(),
                            world.editors().len()
                        );
                        Ok(())
                    }
                    _ => {
                        eprintln!(
                            "usage:\n  worlds-host checkpoint save [<name>] [--state <dir>] [--max-auto <n>]\n  worlds-host checkpoint list [--state <dir>]\n  worlds-host checkpoint restore <name> [--state <dir>]"
                        );
                        Ok(())
                    }
                }
            }
            _ => {
                eprintln!(
                    "usage:\n  worlds-host host [--local] [--state <dir>] [--name <display>] [--grant <endpoint-id>]\n  worlds-host join <ticket> [--local] [--edit] [--state <dir>] [--name <display>]\n  worlds-host checkpoint save [<name>] [--state <dir>] [--max-auto <n>]\n  worlds-host checkpoint list [--state <dir>]\n  worlds-host checkpoint restore <name> [--state <dir>]"
                );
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
