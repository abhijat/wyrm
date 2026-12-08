use crate::arena::{AllocatorReport, AllocatorReportDelta};
use crate::parsing::info_iterator;
use chrono::{DateTime, Utc};
use rmcp::schemars;
use std::collections::{BTreeMap, HashMap, HashSet};

const MIB: u64 = 1024 * 1024;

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
    /// Signed byte change for each memory class reported in either snapshot.
    /// A class reported in only one snapshot has a null delta.
    memory_by_class: BTreeMap<String, Option<i128>>,
    /// Signed change in heap usage reported by Dragonfly, in bytes.
    used_memory: Option<i128>,
    /// Signed change in the resident set size of the Dragonfly process, in bytes.
    used_memory_rss: Option<i128>,
    /// Signed change in the configured memory limit, in bytes. A positive value means the limit rose.
    maxmemory: Option<i128>,
    /// Current RSS-minus-heap gap minus the baseline gap, in bytes. A positive value means
    /// RSS increased relative to heap usage. Null if either gap is missing or the difference
    /// exceeds the signed integer range.
    rss_gap_bytes: Option<i128>,
    /// Net changes in reserved, committed, used, and wasted bytes for each heap across all
    /// reported shards. Each change is the current heap total minus its baseline total.
    allocator_report_delta: AllocatorReportDelta,
}

impl MemoryDelta {
    pub(crate) fn findings(&self) -> Vec<Finding> {
        let mut findings = vec![];
        let data = &self.allocator_report_delta.data_total;

        let used_bytes = data.used_bytes;
        let committed_bytes = data.committed_bytes;
        let wasted_bytes = data.wasted_bytes;

        if used_bytes < 0 && committed_bytes == 0 && wasted_bytes > 0 {
            findings.push(Finding {
                id: FindingId::DataHeapUsageFellCommittedFlat,
                message: format!(
                    "Since the baseline, data heap usage fell by {} bytes. Committed capacity stayed \
                     flat and unused capacity grew by {wasted_bytes} bytes.",
                    used_bytes.unsigned_abs()
                ),
            })
        }

        findings.extend(self.client_read_buffer_growth());
        findings
    }

    fn client_read_buffer_growth(&self) -> Option<Finding> {
        if self.connected_clients != Some(0) {
            return None;
        }

        let read_buffer_growth = self
            .memory_by_class
            .get("client_read_buffer")
            .copied()
            .flatten()?;

        if read_buffer_growth < i128::from(MIB) {
            return None;
        }

        Some(Finding {
            id: FindingId::ClientReadBuffersGrowWithStableClientCount,
            message: format!(
                "Client count unchanged but read buffers grew by {} bytes",
                read_buffer_growth
            ),
        })
    }
}

fn delta(after: Option<u64>, before: Option<u64>) -> Option<i128> {
    let delta = i128::from(after?) - i128::from(before?);
    Some(delta)
}

fn class_deltas(
    current: &HashMap<String, u64>,
    baseline: &HashMap<String, u64>,
) -> BTreeMap<String, Option<i128>> {
    let mut keys: HashSet<_> = current.keys().collect();
    keys.extend(baseline.keys());
    keys.into_iter()
        .map(|key| {
            let after = current.get(key).copied();
            let before = baseline.get(key).copied();
            (key.clone(), delta(after, before))
        })
        .collect()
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
    /// Allocator statistics for the data and backing heaps. Within each heap, `aggregate` sums
    /// the reported shards by block size. Use `aggregate` for totals and `threads` to see how
    /// those totals are distributed across shards.
    pub(crate) allocator_report: AllocatorReport,
}

impl MemoryReport {
    pub(crate) fn new(
        snapshot: MemorySnapshot,
        memory_by_class: HashMap<String, u64>,
        allocator_report: AllocatorReport,
    ) -> Self {
        Self {
            used_memory: snapshot.used_memory,
            used_memory_rss: snapshot.used_memory_rss,
            maxmemory: snapshot.maxmemory,
            rss_gap_bytes: snapshot.rss_gap_bytes(),
            memory_by_class,
            connected_clients: snapshot.connected_clients,
            collected_at: Utc::now(),
            allocator_report,
        }
    }

    pub(crate) fn delta_since(&self, baseline: &MemoryReport) -> MemoryDelta {
        let connected_clients = delta(self.connected_clients, baseline.connected_clients);
        let memory_by_class = class_deltas(&self.memory_by_class, &baseline.memory_by_class);
        let used_memory = delta(self.used_memory, baseline.used_memory);
        let used_memory_rss = delta(self.used_memory_rss, baseline.used_memory_rss);
        let maxmemory = delta(self.maxmemory, baseline.maxmemory);
        let rss_gap_bytes = self
            .rss_gap_bytes
            .zip(baseline.rss_gap_bytes)
            .map(|(after, before)| after.checked_sub(before))
            .flatten();
        let allocator_report_delta = self
            .allocator_report
            .delta_since(&baseline.allocator_report);
        MemoryDelta {
            from: baseline.collected_at,
            to: self.collected_at,
            connected_clients,
            memory_by_class,
            used_memory,
            used_memory_rss,
            maxmemory,
            rss_gap_bytes,
            allocator_report_delta,
        }
    }

    pub(crate) fn findings(&self) -> Vec<Finding> {
        self.allocator_report.findings()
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

#[derive(serde::Serialize, schemars::JsonSchema, PartialEq, Debug)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FindingId {
    AllocWasteDominatedByBlockSize,
    DataHeapUsageFellCommittedFlat,
    ClientReadBuffersGrowWithStableClientCount,
}

#[derive(serde::Serialize, schemars::JsonSchema, Debug)]
pub(crate) struct Finding {
    /// Stable identifier of the rule that matched. Use this field to select findings in code.
    pub(crate) id: FindingId,
    /// Human-readable explanation of the observed change and its measured values.
    pub(crate) message: String,
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn client_read_buffer_growth_cases() {
        let report = |num_clients: Option<u64>, buffer_bytes: Option<u64>| {
            let mut classes = HashMap::new();
            if let Some(bytes) = buffer_bytes {
                classes.insert("client_read_buffer".to_owned(), bytes);
            }

            MemoryReport::new(
                MemorySnapshot {
                    connected_clients: num_clients,
                    ..Default::default()
                },
                classes,
                AllocatorReport::empty(),
            )
        };

        let baseline = report(Some(4), Some(MIB));

        for clients in [Some(10), Some(3), None] {
            let findings = report(clients, Some(2 * MIB))
                .delta_since(&baseline)
                .findings();
            assert!(
                !findings
                    .iter()
                    .any(|f| f.id == FindingId::ClientReadBuffersGrowWithStableClientCount),
                "unexpected read-buffer finding with current client count {clients:?}"
            );
        }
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
                AllocatorReport::empty(),
            )
        };

        let before = report(Some(2));
        let after = report(Some(88));

        assert_eq!(after.delta_since(&before).connected_clients, Some(86));
        assert_eq!(before.delta_since(&after).connected_clients, Some(-86));

        let change = after.delta_since(&before);
        assert_eq!(change.from, before.collected_at);
        assert_eq!(change.to, after.collected_at);
    }
}
