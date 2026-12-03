use crate::metrics::MetricsCollector;
use redis::aio::ConnectionManager;
use rmcp::ServerHandler;
use rmcp::model::{ServerCapabilities, ServerConfig};

pub(crate) struct Wyrm {
    connection: ConnectionManager,
    metrics: MetricsCollector,
}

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
}

impl ServerHandler for Wyrm {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
    }
}
