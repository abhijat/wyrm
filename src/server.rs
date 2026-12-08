use crate::arena::{AllocatorReport, HeapKind, parse_arena_summary};
use crate::memory::{MemoryDelta, MemoryReport, parse_memory_info};
use crate::metrics::{MetricsCollector, memory_by_class, samples};
use anyhow::Context;
use redis::aio::ConnectionManager;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{Json, tool, tool_router};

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

        let data_raw = self.run_command("MEMORY ARENA SUMMARY").await?;
        let data =
            parse_arena_summary(&data_raw, HeapKind::Data).context("parsing data heap summary")?;

        let backing_raw = self.run_command("MEMORY ARENA SUMMARY BACKING").await?;
        let backing = parse_arena_summary(&backing_raw, HeapKind::Backing)
            .context("parsing backing heap summary")?;

        let allocator_report = AllocatorReport { data, backing };

        Ok(MemoryReport::new(snapshot, mem_by_class, allocator_report))
    }

    #[tool(
        description = "Inspect current Dragonfly heap usage, process RSS, RSS minus heap usage, \
        memory limit, memory by class (all in bytes), and connected client count. Call with no \
        arguments to take a snapshot. To compare two snapshots, pass the earlier report from \
        the same instance as baseline. The response adds net changes in client count, heap usage, \
        process RSS, the RSS-minus-heap gap, the configured limit, and each reported memory class."
    )]
    async fn report_memory(
        &self,
        Parameters(ReportMemoryParams { baseline }): Parameters<ReportMemoryParams>,
    ) -> Result<Json<ReportMemoryResponse>, String> {
        let current = self
            .collect_memory_report()
            .await
            .map_err(|err| format!("Failed to collect memory report: {err:#}"))?;
        let delta = baseline.map(|baseline| current.delta_since(&baseline));
        Ok(Json(ReportMemoryResponse { current, delta }))
    }
}

#[derive(serde::Deserialize, rmcp::schemars::JsonSchema)]
struct ReportMemoryParams {
    /// Optional earlier snapshot from the same Dragonfly instance. Pass the structuredContent
    /// object returned by a previous report_memory call, including its collected_at timestamp.
    baseline: Option<MemoryReport>,
}

/// Current snapshot fields appear at the top level. Supplying a baseline also returns a delta.
#[derive(serde::Serialize, rmcp::schemars::JsonSchema)]
struct ReportMemoryResponse {
    #[serde(flatten)]
    current: MemoryReport,

    /// Net changes from the supplied baseline to the current snapshot.
    #[serde(skip_serializing_if = "Option::is_none")]
    delta: Option<MemoryDelta>,
}
