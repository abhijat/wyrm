use crate::memory::{MemoryReport, parse_memory_info};
use crate::metrics::{MetricsCollector, memory_by_class, samples};
use redis::aio::ConnectionManager;
use rmcp::model::{ServerCapabilities, ServerConfig};
use rmcp::{Json, ServerHandler, tool, tool_router};

pub(crate) struct Wyrm {
    connection: ConnectionManager,
    metrics: MetricsCollector,
}

#[tool_router(server_handler)]
impl Wyrm {
    pub(crate) fn new(connection: ConnectionManager, metrics: MetricsCollector) -> Self {
        Self {
            connection,
            metrics,
        }
    }

    async fn run_command(&self, cmd: &str) -> anyhow::Result<String> {
        let cmd: Vec<_> = cmd.split_whitespace().collect();
        let mut command = redis::cmd(cmd[0]);
        for arg in cmd.iter().skip(1) {
            command.arg(arg);
        }
        let mut conn = self.connection.clone();
        let raw: String = command.query_async(&mut conn).await?;
        Ok(raw)
    }

    async fn collect_memory_report(&self) -> anyhow::Result<MemoryReport> {
        let info = self.run_command("INFO MEMORY CLIENTS").await?;
        let snapshot = parse_memory_info(&info)?;

        let samples = samples(&self.metrics.fetch().await?)?;
        let mem_by_class = memory_by_class(&samples)?;

        Ok(MemoryReport::new(snapshot, mem_by_class))
    }

    #[tool(
        description = "Inspect current memory usage on one Dragonfly instance. Returns heap usage, \
        process RSS, RSS minus heap usage, the configured memory limit, and gauges by memory class. \
        Memory values are in bytes. Includes the current client connection count for interpreting \
        connection memory usage."
    )]
    async fn report_memory(&self) -> Result<Json<MemoryReport>, String> {
        let report = self
            .collect_memory_report()
            .await
            .map_err(|err| format!("Failed to collect memory report: {err}"))?;
        Ok(Json(report))
    }
}
