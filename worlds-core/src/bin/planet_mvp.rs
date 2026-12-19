use anyhow::Result;
use tokio_util::sync::CancellationToken;
use worlds_core::net::direct::{run_host, run_join, DirectConfig};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let shutdown = CancellationToken::new();
    let ctrl_c = shutdown.clone();
    tokio::spawn(async move {
        let _ = tokio::signal::ctrl_c().await;
        ctrl_c.cancel();
    });

    match args.get(1).map(|s| s.as_str()) {
        Some("host") => run_host(shutdown, None, DirectConfig::default()).await,
        Some("join") => {
            let ticket_str = args
                .get(2)
                .expect("Usage: cargo run --bin planet_mvp -- join <ticket>");
            run_join(ticket_str, shutdown, None, DirectConfig::default()).await
        }
        _ => {
            eprintln!(
                "Usage:\n  cargo run --bin planet_mvp -- host\n  cargo run --bin planet_mvp -- join <ticket>"
            );
            Ok(())
        }
    }
}
