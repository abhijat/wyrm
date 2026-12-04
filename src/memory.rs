use crate::parsing::info_iterator;
use chrono::{DateTime, Utc};
use rmcp::schemars;
use std::collections::HashMap;

/// Each change is the current value minus the baseline value. Zero means the endpoint
/// values were equal. A null change means the measurement was missing from either snapshot.
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct MemoryDelta {
    /// UTC collection time of the baseline snapshot.
    from: DateTime<Utc>,
    /// UTC collection time of the current snapshot.
    to: DateTime<Utc>,
    /// Signed change in the number of connected clients.
    connected_clients: Option<i128>,
    /// Signed change in direct connection memory, in bytes, from memory_by_class.connection.
    connection_bytes: Option<i128>,
}

fn delta(after: Option<u64>, before: Option<u64>) -> Option<i128> {
    let delta = i128::from(after?) - i128::from(before?);
    Some(delta)
}

/// Memory usage and client connection count for one Dragonfly instance.
/// A null value means the measurement was unavailable.
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct MemoryReport {
    /// Heap usage in bytes reported by Dragonfly's INFO MEMORY.
    pub(crate) used_memory: Option<u64>,
    /// Resident set size (RSS) of the Dragonfly process in bytes.
    pub(crate) used_memory_rss: Option<u64>,
    /// Dragonfly's configured memory limit in bytes. Process RSS can exceed this value.
    pub(crate) maxmemory: Option<u64>,
    /// Signed difference in bytes, calculated as used_memory_rss minus used_memory.
    /// Identifying the cause of a gap requires additional evidence.
    pub(crate) rss_gap_bytes: Option<i128>,
    /// Gauges in bytes from Dragonfly's metrics endpoint, keyed by class. object_used measures
    /// object storage and table_used measures table storage. connection estimates direct memory
    /// for active non-replication-flow connections. client_read_buffer measures input buffer
    /// capacity separately. fiberstack_vms measures virtual memory for fiber stacks. Use these
    /// gauges individually; their sum does not represent total RSS.
    pub(crate) memory_by_class: HashMap<String, u64>,
    /// Number of client connections across all listeners when Dragonfly collected INFO CLIENTS.
    pub(crate) connected_clients: Option<u64>,
    /// UTC time when Wyrm finished collecting this snapshot.
    pub(crate) collected_at: DateTime<Utc>,
}

impl MemoryReport {
    pub(crate) fn new(snapshot: MemorySnapshot, memory_by_class: HashMap<String, u64>) -> Self {
        Self {
            used_memory: snapshot.used_memory,
            used_memory_rss: snapshot.used_memory_rss,
            maxmemory: snapshot.maxmemory,
            rss_gap_bytes: snapshot.rss_gap_bytes(),
            memory_by_class,
            connected_clients: snapshot.connected_clients,
            collected_at: Utc::now(),
        }
    }

    pub(crate) fn delta_since(&self, baseline: &MemoryReport) -> MemoryDelta {
        let connected_clients = delta(self.connected_clients, baseline.connected_clients);
        let connection_bytes = delta(
            self.memory_by_class.get("connection").copied(),
            baseline.memory_by_class.get("connection").copied(),
        );
        MemoryDelta {
            from: baseline.collected_at,
            to: self.collected_at,
            connected_clients,
            connection_bytes,
        }
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, schemars::JsonSchema)]
pub(crate) struct MemoryConsumers {
    pub(crate) pipeline_cache_bytes: Option<u64>,
    pub(crate) dispatch_queue_bytes: Option<u64>,
    pub(crate) pipeline_queue_bytes: Option<u64>,
    pub(crate) used_memory_lua: Option<u64>,
    pub(crate) tls_bytes: Option<u64>,
    pub(crate) replication_streaming_buffer_bytes: Option<u64>,
    pub(crate) replication_full_sync_buffer_bytes: Option<u64>,
    pub(crate) psync_buffer_bytes: Option<u64>,
    pub(crate) snapshot_serialization_bytes: Option<u64>,
}

#[derive(Default, serde::Serialize, schemars::JsonSchema)]
pub(crate) struct MemorySnapshot {
    pub(crate) used_memory: Option<u64>,
    pub(crate) used_memory_rss: Option<u64>,
    pub(crate) maxmemory: Option<u64>,
    pub(crate) named_consumers: MemoryConsumers,
    pub(crate) connected_clients: Option<u64>,
}

impl MemorySnapshot {
    pub(crate) fn rss_gap_bytes(&self) -> Option<i128> {
        let used = self.used_memory? as i128;
        let rss = self.used_memory_rss? as i128;
        Some(rss - used)
    }
}

pub(crate) fn parse_memory_info(input: &str) -> anyhow::Result<MemorySnapshot> {
    macro_rules! set_bytes {
        ($val:expr, $obj:ident.$fld:ident) => {
            $obj.$fld = Some(crate::parsing::parse_u64($val, stringify!($fld))?)
        };
        ($val:expr, $obj:ident.$sub:ident.$fld:ident) => {
            $obj.$sub.$fld = Some(crate::parsing::parse_u64($val, stringify!($fld))?)
        };
    }
    let mut s = MemorySnapshot::default();
    for (k, v) in info_iterator(input) {
        match k.trim() {
            "used_memory" => set_bytes!(v, s.used_memory),
            "used_memory_rss" => set_bytes!(v, s.used_memory_rss),
            "maxmemory" => set_bytes!(v, s.maxmemory),
            "pipeline_cache_bytes" => set_bytes!(v, s.named_consumers.pipeline_cache_bytes),
            "dispatch_queue_bytes" => set_bytes!(v, s.named_consumers.dispatch_queue_bytes),
            "pipeline_queue_bytes" => set_bytes!(v, s.named_consumers.pipeline_queue_bytes),
            "used_memory_lua" => set_bytes!(v, s.named_consumers.used_memory_lua),
            "tls_bytes" => set_bytes!(v, s.named_consumers.tls_bytes),
            "replication_streaming_buffer_bytes" => {
                set_bytes!(v, s.named_consumers.replication_streaming_buffer_bytes)
            }
            "replication_full_sync_buffer_bytes" => {
                set_bytes!(v, s.named_consumers.replication_full_sync_buffer_bytes)
            }
            "psync_buffer_bytes" => set_bytes!(v, s.named_consumers.psync_buffer_bytes),
            "snapshot_serialization_bytes" => {
                set_bytes!(v, s.named_consumers.snapshot_serialization_bytes)
            }
            "connected_clients" => set_bytes!(v, s.connected_clients),
            _ => {}
        }
    }
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::parser::ValueSource::DefaultValue;

    #[test]
    fn rss_gap_bytes_cases() {
        let delta = parse_memory_info("# Memory\r\nused_memory:1000\r\nused_memory_rss:1400\r\n")
            .unwrap()
            .rss_gap_bytes();
        assert_eq!(delta, Some(400));
        let delta = parse_memory_info("# Memory\r\nused_memory:1000\r\nused_memory_rss:400\r\n")
            .unwrap()
            .rss_gap_bytes();
        assert_eq!(delta, Some(-600));
        let delta = parse_memory_info("# Memory\r\nused_memoryX:1000\r\nused_memory_rss:400\r\n")
            .unwrap()
            .rss_gap_bytes();
        assert!(delta.is_none());
    }

    #[test]
    fn parse_memory_info_fields() {
        let input = "
# Memory
used_memory:1048576
used_memory_rss:1572864
maxmemory:8388608
pipeline_cache_bytes:128
dispatch_queue_bytes:256
pipeline_queue_bytes:0
used_memory_lua:4096
tls_bytes:512
replication_streaming_buffer_bytes:8192
replication_full_sync_buffer_bytes:16384
psync_buffer_bytes:32768
snapshot_serialization_bytes:65536
";
        let p = parse_memory_info(input).unwrap();
        assert_eq!(p.used_memory, Some(1048576));
        assert_eq!(p.named_consumers.pipeline_cache_bytes, Some(128));
        assert_eq!(p.named_consumers.snapshot_serialization_bytes, Some(65536));
    }

    #[test]
    fn delta_of_reports() {
        let report = |clients| {
            let snapshot = MemorySnapshot {
                connected_clients: clients,
                ..Default::default()
            };
            MemoryReport::new(
                snapshot,
                HashMap::from([("connection".to_owned(), clients.unwrap_or(0))]),
            )
        };

        let before = report(Some(2));
        let after = report(Some(88));

        assert_eq!(after.delta_since(&before).connected_clients, Some(86));
        assert_eq!(before.delta_since(&after).connected_clients, Some(-86));
        assert_eq!(after.delta_since(&before).connection_bytes, Some(86));

        let change = after.delta_since(&before);
        assert_eq!(change.connection_bytes, Some(86));
        assert_eq!(change.from, before.collected_at);
        assert_eq!(change.to, after.collected_at);
    }
}
