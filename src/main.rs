use crate::metrics::MetricsCollector;
use anyhow::Context;
use clap::Parser;
use redis::aio::ConnectionManager;
use rmcp::ServiceExt;
use rmcp::transport::stdio;
use serde::Deserialize;
use server::Wyrm;
use std::fs;
use std::path::{Path, PathBuf};

mod arena;
mod connection;
mod memory;
mod metrics;
mod parsing;
mod server;

#[derive(Parser, Debug)]
#[command(version, about, long_about=None)]
struct Args {
    #[arg(short, long)]
    config_file: PathBuf,
}

#[derive(Deserialize)]
struct Config {
    dragonfly_url: String,
    metrics_url: String,
}

fn load_config(p: &Path) -> anyhow::Result<Config> {
    let data = fs::read_to_string(p)?;
    let config = toml::from_str(&data)?;
    Ok(config)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let config = load_config(&args.config_file)?;

    let metrics =
        MetricsCollector::new(&config.metrics_url).context("invalid metrics configuration")?;
    metrics
        .fetch()
        .await
        .context("failed to fetch Dragonfly metrics")?;

    let client = redis::Client::open(config.dragonfly_url)?;
    let connection = ConnectionManager::new(client).await?;
    let service = Wyrm::new(connection, metrics).serve(stdio()).await?;
    service.waiting().await?;
    Ok(())
}
