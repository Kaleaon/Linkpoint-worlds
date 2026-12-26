use std::path::PathBuf;

use clap::{Parser, Subcommand};

use linkpoint_worlds::app::{run_app_with_profile, LaunchProfileOptions};
use linkpoint_worlds::net::NetMode;

#[derive(Parser, Debug)]
#[command(
    name = "linkpoint-worlds",
    about = "Playable Bevy + Rapier + Loro + iroh spherical planetoid vertical slice"
)]
struct Cli {
    /// Path to the shared player profile JSON file (defaults to ~/.linkpoint-worlds/profile.json).
    #[arg(long, global = true)]
    profile_path: Option<PathBuf>,
    /// Override player display name for this session.
    #[arg(long, global = true)]
    display_name: Option<String>,
    /// Override default avatar preset index for this session.
    #[arg(long, global = true)]
    avatar_preset: Option<usize>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Host a private spherical planetoid session and print a shareable EndpointTicket.
    Host {
        /// Deterministic world seed.
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Planet radius in meters.
        #[arg(long, default_value_t = 32.0)]
        radius: f32,
        /// Path to the persisted world snapshot file (defaults to ~/.linkpoint-worlds/world.loro).
        #[arg(long)]
        world: Option<PathBuf>,
        /// Disable loading from or saving to disk for this session.
        #[arg(long, default_value_t = false)]
        no_save: bool,
    },
    /// Join an existing planetoid session using a host's EndpointTicket.
    Join {
        /// EndpointTicket printed by the host.
        ticket: String,
        /// Disable saving profile changes back to disk for this session.
        #[arg(long, default_value_t = false)]
        no_save: bool,
    },
    /// Launch a solo offline planetoid session without networking.
    Offline {
        /// Deterministic world seed.
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Planet radius in meters.
        #[arg(long, default_value_t = 32.0)]
        radius: f32,
        /// Path to the persisted world snapshot file (defaults to ~/.linkpoint-worlds/world.loro).
        #[arg(long)]
        world: Option<PathBuf>,
        /// Disable loading from or saving to disk for this session.
        #[arg(long, default_value_t = false)]
        no_save: bool,
    },
}

fn main() {
    let cli = Cli::parse();
    let (mode, no_save) = match cli.command {
        None => (
            NetMode::Host {
                seed: 42,
                radius: 32.0,
                world_path: None,
                no_save: false,
            },
            false,
        ),
        Some(Command::Host {
            seed,
            radius,
            world,
            no_save,
        }) => (
            NetMode::Host {
                seed,
                radius,
                world_path: world,
                no_save,
            },
            no_save,
        ),
        Some(Command::Join { ticket, no_save }) => (NetMode::Join { ticket }, no_save),
        Some(Command::Offline {
            seed,
            radius,
            world,
            no_save,
        }) => (
            NetMode::Offline {
                seed,
                radius,
                world_path: world,
                no_save,
            },
            no_save,
        ),
    };

    let profile_opts = LaunchProfileOptions {
        profile_path: cli.profile_path,
        display_name: cli.display_name,
        avatar_preset: cli.avatar_preset,
        no_save,
    };

    run_app_with_profile(mode, profile_opts);
}
