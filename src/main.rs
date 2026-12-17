use clap::{Parser, Subcommand};

use linkpoint_worlds::app::run_app;
use linkpoint_worlds::net::NetMode;

#[derive(Parser, Debug)]
#[command(
    name = "linkpoint-worlds",
    about = "Playable Bevy + Rapier + Loro + iroh spherical planetoid vertical slice"
)]
struct Cli {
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
    },
    /// Join an existing planetoid session using a host's EndpointTicket.
    Join {
        /// EndpointTicket printed by the host.
        ticket: String,
    },
    /// Launch a solo offline planetoid session without networking.
    Offline {
        /// Deterministic world seed.
        #[arg(long, default_value_t = 42)]
        seed: u64,
        /// Planet radius in meters.
        #[arg(long, default_value_t = 32.0)]
        radius: f32,
    },
}

fn main() {
    let cli = Cli::parse();
    let mode = match cli.command {
        None => NetMode::Host {
            seed: 42,
            radius: 32.0,
        },
        Some(Command::Host { seed, radius }) => NetMode::Host { seed, radius },
        Some(Command::Join { ticket }) => NetMode::Join { ticket },
        Some(Command::Offline { seed, radius }) => NetMode::Offline { seed, radius },
    };

    run_app(mode);
}
