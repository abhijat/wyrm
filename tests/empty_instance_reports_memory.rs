use anyhow::{Context, Result, bail, ensure};
use redis::aio::MultiplexedConnection;
use redis::{Client, ConnectionLike};
use rmcp::model::CallToolRequestParams;
use rmcp::serde_json::{Value, json};
use rmcp::service::RunningService;
use rmcp::transport::{ConfigureCommandExt, TokioChildProcess};
use rmcp::{RoleClient, ServiceExt, serde_json};
use std::collections::HashMap;
use std::fs;
use std::process::{Child, Command};
use std::time::Duration;
use tempfile::TempDir;

const DFLY: &str = "/home/abhijat/dev/cc/dragonfly/build-dbg/dragonfly";

type WyrmClient = RunningService<RoleClient, ()>;

struct TestDfly {
    child: Child,
    data_dir: TempDir,
    client: Client,
}

impl TestDfly {
    async fn conn(&self) -> Result<MultiplexedConnection> {
        let c = self.client.get_multiplexed_async_connection().await?;
        Ok(c)
    }

    async fn wait_ready(&mut self) -> Result<()> {
        let client = redis::Client::open("redis://127.0.0.1:16379")?;
        loop {
            if let Some(exited) = self.child.try_wait()? {
                bail!("dragonfly died early with status {exited}");
            }

            let mut conn = match client.get_multiplexed_async_connection().await {
                Ok(conn) => conn,
                Err(err) if err.is_connection_dropped() => {
                    eprintln!("Dragonfly readiness: retrying connection after {err}");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
                Err(err) => return Err(err.into()),
            };

            let reply: String = redis::cmd("PING")
                .query_async(&mut conn)
                .await
                .context("ready PING")?;
            ensure!(reply == "PONG");

            let info: String = redis::cmd("INFO")
                .arg("SERVER")
                .query_async(&mut conn)
                .await
                .context("INFO SERVER")?;

            let expected = format!("process_id:{}", self.child.id());

            ensure!(
                info.lines().any(|line| line == expected),
                "wrong process answered"
            );
            return Ok(());
        }
    }

    async fn start() -> Result<Self> {
        let data_dir = TempDir::with_prefix("wyrm-dfly-")?;
        let mut command = Command::new(DFLY);
        let child = command
            .args([
                "--bind=127.0.0.1",
                "--port=16379",
                "--proactor_threads=1",
                "--maxmemory=1G",
            ])
            .arg("--dir")
            .arg(data_dir.path())
            .spawn()?;

        let client = Client::open("redis://127.0.0.1:16379")?;
        let mut dfly = TestDfly {
            child,
            data_dir,
            client,
        };
        tokio::time::timeout(Duration::from_secs(5), dfly.wait_ready()).await??;

        Ok(dfly)
    }
}

impl Drop for TestDfly {
    fn drop(&mut self) {
        let pid = self.child.id();
        if let Err(err) = self.child.kill() {
            eprintln!("Failed to kill dragonfly {pid}, {err}");
            return;
        }

        if let Err(err) = self.child.kill() {
            eprintln!("Failed to reap dragonfly {pid}, {err}");
        }
    }
}

async fn start_wyrm(dfly: &TestDfly) -> Result<WyrmClient> {
    let config = HashMap::from([
        ("dragonfly_url", "redis://127.0.0.1:16379"),
        ("metrics_url", "http://127.0.0.1:16379/metrics"),
    ]);
    let config_path = dfly.data_dir.path().join("w.toml");
    fs::write(&config_path, toml::to_string_pretty(&config)?)?;

    let exe = env!("CARGO_BIN_EXE_wyrm");

    let transport = TokioChildProcess::new(tokio::process::Command::new(exe).configure(|cmd| {
        cmd.arg("--config-file").arg(&config_path);
    }))?;

    let client = ().serve(transport).await?;
    Ok(client)
}

async fn report_memory(wyrm_client: &WyrmClient) -> Result<Value> {
    let reply = wyrm_client
        .call_tool(CallToolRequestParams::new("report_memory"))
        .await?;
    ensure!(
        reply.is_error != Some(true),
        "report memory failed: {:?}",
        reply.content
    );
    reply
        .structured_content
        .context("report_memory returned no structured content")
}

#[tokio::test]
#[ignore = "launches a dragonfly hardcoded binary"]
async fn empty_instance_reports_memory() -> Result<()> {
    let dfly = TestDfly::start().await?;
    let wyrm = start_wyrm(&dfly).await?;

    let report = report_memory(&wyrm).await?;

    assert_eq!(report.as_object().unwrap()["maxmemory"], json!(1073741824));
    wyrm.cancel().await?;

    Ok(())
}

#[tokio::test]
#[ignore = "launches a dragonfly hardcoded binary"]
async fn setting_strings_increases_obj_bytes() -> Result<()> {
    let dfly = TestDfly::start().await?;
    let wyrm = start_wyrm(&dfly).await?;

    let mut conn = dfly.conn().await?;

    macro_rules! save_report {
        ($var:ident) => {
            let $var = report_memory(&wyrm).await?;
            let path = format!("/tmp/{}.json", stringify!($var));
            fs::write(path, &serde_json::to_string_pretty(&$var)?)?;
        };
    }

    save_report!(before);
    let obj_bytes = |report: &Value| {
        report["memory_by_class"]["object_used"]
            .as_u64()
            .context("report is missing object_used field")
    };

    let baseline = obj_bytes(&before)?;

    let objects_to_make = 32;
    let set_keys = async |conn: &mut MultiplexedConnection, payload: Vec<u8>| -> Result<()> {
        for i in 0..objects_to_make {
            redis::cmd("SET")
                .arg(format!("workload:{i:02}"))
                .arg(&payload)
                .query_async::<()>(conn)
                .await?;
        }
        Ok(())
    };
    set_keys(&mut conn, vec![b'p'; 64 * 1024]).await?;

    save_report!(after);
    let after_set = obj_bytes(&after)?;

    let keys: u64 = redis::cmd("DBSIZE").query_async(&mut conn).await?;
    assert_eq!(keys, objects_to_make);

    set_keys(&mut conn, vec![0xff_u8; 64 * 1024]).await?;
    save_report!(after_bin);

    let binary = obj_bytes(&after_bin)?;
    assert!(
        after_set > baseline && binary > after_set,
        "object_used did not grow as expected: {baseline} -> {after_set} -> {binary}"
    );

    let keys: u64 = redis::cmd("DBSIZE").query_async(&mut conn).await?;
    assert_eq!(keys, objects_to_make);

    let to_delete: Vec<_> = (0..objects_to_make)
        .map(|i| format!("workload:{i:02}"))
        .collect();

    let deleted = redis::cmd("DEL")
        .arg(to_delete)
        .query_async::<u32>(&mut conn)
        .await?;
    assert_eq!(deleted, 32);

    let keys: u64 = redis::cmd("DBSIZE").query_async(&mut conn).await?;
    assert_eq!(keys, 0);

    save_report!(after_delete);
    assert_eq!(obj_bytes(&after_delete)?, 0);
    Ok(())
}
