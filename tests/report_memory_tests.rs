use anyhow::{Context, Result, bail, ensure};
use redis::aio::MultiplexedConnection;
use redis::{Client, InfoDict};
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
                "--omit_basic_usage",
                "--minloglevel=2",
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

async fn report_memory(wyrm_client: &WyrmClient, baseline: Option<&Value>) -> Result<Value> {
    let mut request = CallToolRequestParams::new("report_memory");
    if let Some(baseline) = baseline {
        let args = [("baseline".to_owned(), baseline.clone())];
        request = request.with_arguments(args.into_iter().collect());
    }
    let reply = wyrm_client.call_tool(request).await?;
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

    let report = report_memory(&wyrm, None).await?;
    assert_eq!(report["maxmemory"], json!(1 << 30));

    for section in ["data", "backing"] {
        assert!(report["allocator_report"][section]["aggregate"]["size_classes"].is_object());
    }
    wyrm.cancel().await?;

    Ok(())
}

async fn capture_report(wyrm: &WyrmClient, phase: &str, baseline: Option<&Value>) -> Result<Value> {
    let report = report_memory(&wyrm, baseline).await?;
    let path = format!("/tmp/{}.json", phase);
    fs::write(path, &serde_json::to_string_pretty(&report)?)?;
    Ok(report)
}

fn class_bytes(report: &Value, class: &str) -> Result<u64> {
    report["memory_by_class"][class]
        .as_u64()
        .context("report is missing object_used field")
}

#[tokio::test]
#[ignore = "launches a dragonfly hardcoded binary"]
async fn setting_strings_increases_obj_bytes() -> Result<()> {
    let dfly = TestDfly::start().await?;
    let wyrm = start_wyrm(&dfly).await?;

    let mut conn = dfly.conn().await?;

    let baseline_report = capture_report(&wyrm, "baseline", None).await?;
    let baseline = class_bytes(&baseline_report, "object_used")?;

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

    let ascii = capture_report(&wyrm, "after_ascii_set", None).await?;
    let after_set = class_bytes(&ascii, "object_used")?;

    let keys: u64 = redis::cmd("DBSIZE").query_async(&mut conn).await?;
    assert_eq!(keys, objects_to_make);

    set_keys(&mut conn, vec![0xff_u8; 64 * 1024]).await?;
    let binary_report = capture_report(&wyrm, "after_binary_set", None).await?;
    let binary = class_bytes(&binary_report, "object_used")?;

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

    let after_delete = capture_report(&wyrm, "after_delete", Some(&binary_report)).await?;
    assert_eq!(class_bytes(&after_delete, "object_used")?, 0);
    let obj_used_delta = &after_delete["delta"]["memory_by_class"]["object_used"]
        .as_i64()
        .context("not a number")?;
    assert_eq!(*obj_used_delta, -i64::try_from(binary)?);
    Ok(())
}

async fn connected_clients(report: &Value) -> Result<u64> {
    report["connected_clients"]
        .as_u64()
        .context("Missing connected clients field")
}

#[tokio::test]
#[ignore = "hardcoded path"]
async fn connection_dominated_workload() -> Result<()> {
    let dfly = TestDfly::start().await?;
    let wyrm = start_wyrm(&dfly).await?;

    let mut conn = dfly.conn().await?;

    let clients_before = capture_report(&wyrm, "clients_before", None).await?;
    let baseline_clients = connected_clients(&clients_before).await?;

    let mut clients = Vec::new();
    for _ in 0..32 {
        clients.push(dfly.conn().await?);
    }

    let while_connected = capture_report(&wyrm, "while_connected", None).await?;
    assert_eq!(
        connected_clients(&while_connected).await?,
        baseline_clients + 32
    );

    let args = [("baseline".to_owned(), clients_before.clone())];
    let request =
        CallToolRequestParams::new("report_memory").with_arguments(args.into_iter().collect());

    let reply = wyrm.call_tool(request).await?;
    let reply = reply.structured_content.context("no content")?;
    let delta = reply.get("delta").context("no delta field")?;
    let delta = delta.get("connected_clients").context("no field")?.as_u64();
    assert_eq!(delta, Some(32));

    drop(clients);

    let mut poller = async || -> Result<()> {
        loop {
            let info: InfoDict = redis::cmd("INFO")
                .arg("CLIENTS")
                .query_async(&mut conn)
                .await?;
            let count: u64 = info
                .get("connected_clients")
                .context("no connected_clients field!")?;
            if count == baseline_clients {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };

    tokio::time::timeout(Duration::from_secs(5), poller())
        .await
        .with_context(|| {
            format!("timed out waiting for connection count to go to {baseline_clients}")
        })??;
    let after_clients_gone = capture_report(&wyrm, "after_clients_gone", None).await?;

    let before = class_bytes(&clients_before, "connection")?;
    let open = class_bytes(&while_connected, "connection")?;
    let closed = class_bytes(&after_clients_gone, "connection")?;

    assert!(open > before, "opening conns: {before} -> {open} bytes");
    assert!(closed < open, "closing conns: {open} -> {closed} bytes");

    let objects = class_bytes(&clients_before, "object_used")?;
    assert_eq!(class_bytes(&while_connected, "object_used")?, objects);
    assert_eq!(class_bytes(&after_clients_gone, "object_used")?, objects);

    Ok(())
}

#[track_caller]
fn assert_has_findings(v: &Value, findings_expected: &[&str]) {
    let findings = v["findings"].as_array().expect("expected findings array");
    for &id in findings_expected {
        assert!(findings.iter().any(|finding| finding["id"] == id));
    }
}

#[tokio::test]
#[ignore = "hardcoded path"]
async fn alternating_deletes_for_allocator_delta() -> Result<()> {
    let dfly = TestDfly::start().await?;
    let wyrm = start_wyrm(&dfly).await?;

    let mut conn = dfly.conn().await?;

    let payload = vec![0xff_u8; 1024];
    let num_keys = 4096;

    for i in 0..num_keys {
        let key = format!("frag:{i:04}");
        redis::cmd("SET")
            .arg(&key)
            .arg(&payload)
            .query_async::<()>(&mut conn)
            .await?;
    }

    let baseline_report = capture_report(&wyrm, "baseline", None).await?;

    let keys_to_delete: Vec<_> = (0..num_keys)
        .step_by(3)
        .map(|i| format!("frag:{i:04}"))
        .collect();
    let num_deleted = redis::cmd("DEL")
        .arg(&keys_to_delete)
        .query_async::<usize>(&mut conn)
        .await?;
    assert_eq!(num_deleted, keys_to_delete.len());

    let frag_report = capture_report(&wyrm, "frag", Some(&baseline_report)).await?;
    let used_bytes_after =
        frag_report["delta"]["allocator_report_delta"]["data_total"]["used_bytes"]
            .as_i64()
            .context("missing data_total used_bytes")?;
    assert!(used_bytes_after < 0);

    assert_has_findings(
        &frag_report,
        &[
            "data_heap_usage_fell_committed_flat",
            "alloc_waste_dominated_by_block_size",
        ],
    );
    Ok(())
}

#[tokio::test]
#[ignore = "hardcoded path"]
async fn stable_num_clients_using_more_buffer() -> Result<()> {
    let dfly = TestDfly::start().await?;
    let wyrm = start_wyrm(&dfly).await?;

    let mut conn = dfly.conn().await?;

    let payload = vec![0xff_u8; 128 * 1024];
    let key = "readbuf:payload";
    redis::cmd("SET")
        .arg(&key)
        .arg(&payload)
        .query_async::<()>(&mut conn)
        .await?;

    let num_clients = 64;
    let mut open_conns = vec![];
    for _ in 0..num_clients {
        open_conns.push(dfly.conn().await?);
    }

    let readbuf_before = capture_report(&wyrm, "readbuf_before", None).await?;

    for c in &mut open_conns {
        redis::cmd("SET")
            .arg(&key)
            .arg(&payload)
            .query_async::<()>(c)
            .await?;
    }
    let readbuf_after = capture_report(&wyrm, "readbuf_after", Some(&readbuf_before)).await?;
    let delta = &readbuf_after["delta"];
    assert_eq!(delta["connected_clients"], json!(0));

    let growth = &delta["memory_by_class"]["client_read_buffer"]
        .as_i64()
        .context("unexpected client_read_buffer delta")?;
    assert!(*growth >= 1024 * 1024);

    let id = "client_read_buffers_grow_with_stable_client_count";
    assert_has_findings(&readbuf_after, &[id]);
    Ok(())
}
