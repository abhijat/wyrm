use crate::metrics::MetricsCollector;
use anyhow::Context;
use redis::aio::ConnectionManager;
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use server::Wyrm;
use std::env;

mod arena;
mod connection;
mod memory;
mod metrics;
mod parsing;
mod server;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let metrics_url = env::var("WYRM_METRICS_URL").context("WYRM_METRICS_URL is required")?;
    let metrics = MetricsCollector::new(&metrics_url).context("invalid metrics configuration")?;
    metrics
        .fetch()
        .await
        .context("failed to fetch Dragonfly metrics")?;

    let client = redis::Client::open("redis://127.0.0.1:6379/")?;
    let connection = ConnectionManager::new(client).await?;
    let service = Wyrm::new(connection, metrics).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
