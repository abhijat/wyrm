use crate::parsing::info_iterator;
use rmcp::schemars;
use std::collections::HashMap;

#[derive(serde::Serialize, schemars::JsonSchema)]
pub(crate) struct MemoryReport {
    pub(crate) used_memory: Option<u64>,
    pub(crate) used_memory_rss: Option<u64>,
    pub(crate) maxmemory: Option<u64>,
    pub(crate) rss_gap_bytes: Option<i128>,
    pub(crate) memory_by_class: HashMap<String, u64>,
}

impl MemoryReport {
    pub(crate) fn new(snapshot: MemorySnapshot, memory_by_class: HashMap<String, u64>) -> Self {
        Self {
            used_memory: snapshot.used_memory,
            used_memory_rss: snapshot.used_memory_rss,
            maxmemory: snapshot.maxmemory,
            rss_gap_bytes: snapshot.rss_gap_bytes(),
            memory_by_class,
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
            _ => {}
        }
    }
    Ok(s)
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
}
