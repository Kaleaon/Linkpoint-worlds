use std::str::FromStr;
use std::sync::Arc;

use anyhow::Result;
use iroh::endpoint::presets;
use iroh::Endpoint;
use iroh_tickets::endpoint::EndpointTicket;
use loro::LoroDoc;
use planet_mvp::{
    init_host_doc, run_host_with_shutdown, run_join_with_config, ReconnectConfig, SessionConfig,
    SessionMetrics, ALPN,
};
use tokio_util::sync::CancellationToken;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();

    match args.get(1).map(|s| s.as_str()) {
        Some("host") => run_host().await,
        Some("join") => {
            let ticket_str = args.get(2).expect("Usage: cargo run -- join <ticket>");
            run_join(ticket_str).await
        }
        _ => {
            eprintln!("Usage:\n  cargo run -- host\n  cargo run -- join <ticket>");
            Ok(())
        }
    }
}

async fn run_host() -> Result<()> {
    let endpoint = Endpoint::builder(presets::N0)
        .alpns(vec![ALPN.to_vec()])
        .bind()
        .await?;

    endpoint.online().await;
    let ticket = EndpointTicket::new(endpoint.addr());
    println!("Hosting planet! Share this ticket:\n\n{ticket}\n");

    let doc = init_host_doc()?;
    let metrics = Arc::new(SessionMetrics::default());
    let shutdown = CancellationToken::new();

    run_host_with_shutdown(endpoint, doc, SessionConfig::default(), metrics, shutdown).await
}

async fn run_join(ticket_str: &str) -> Result<()> {
    let ticket = EndpointTicket::from_str(ticket_str)?;
    let endpoint = Endpoint::bind(presets::N0).await?;
    let doc = Arc::new(LoroDoc::new());
    let metrics = Arc::new(SessionMetrics::default());
    let shutdown = CancellationToken::new();

    run_join_with_config(
        endpoint,
        ticket.endpoint_addr().clone(),
        doc,
        SessionConfig::default(),
        ReconnectConfig::default(),
        metrics,
        shutdown,
    )
    .await
}
