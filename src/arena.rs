use crate::memory::{Finding, FindingId};
use anyhow::{Context, anyhow, bail, ensure};
use rmcp::schemars;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HeapKind {
    Data,
    Backing,
}

enum ArenaSection {
    ThreadId(u64),
    Aggregate,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct AllocStats {
    /// Virtual address space reserved for allocator blocks, in bytes.
    pub(crate) reserved_bytes: u64,
    /// Bytes of reserved capacity the allocator has committed for blocks.
    pub(crate) committed_bytes: u64,
    /// Bytes occupied by allocated blocks, counted at their allocator block size.
    pub(crate) used_bytes: u64,
    /// Unused committed capacity in bytes. Each size class contributes the positive part
    /// of committed bytes minus used bytes.
    pub(crate) wasted_bytes: u64,
}

impl AllocStats {
    fn new(cols: &[&str]) -> anyhow::Result<Self> {
        let s = Self {
            reserved_bytes: cols[1].parse()?,
            committed_bytes: cols[2].parse()?,
            used_bytes: cols[3].parse()?,
            wasted_bytes: cols[4].parse()?,
        };
        Ok(s)
    }

    fn add(&mut self, other: &AllocStats) {
        self.reserved_bytes += other.reserved_bytes;
        self.committed_bytes += other.committed_bytes;
        self.used_bytes += other.used_bytes;
        self.wasted_bytes += other.wasted_bytes;
    }

    fn delta_since(&self, baseline: &AllocStats) -> AllocStatsDelta {
        let delta = |after: u64, before: u64| -> i128 { i128::from(after) - i128::from(before) };
        AllocStatsDelta {
            reserved_bytes: delta(self.reserved_bytes, baseline.reserved_bytes),
            committed_bytes: delta(self.committed_bytes, baseline.committed_bytes),
            used_bytes: delta(self.used_bytes, baseline.used_bytes),
            wasted_bytes: delta(self.wasted_bytes, baseline.wasted_bytes),
        }
    }
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct AllocStatsDelta {
    /// Signed change in the virtual address space reserved for blocks, in bytes.
    pub(crate) reserved_bytes: i128,
    /// Signed change in committed allocator capacity, in bytes. Zero means the total was
    /// the same at both snapshots.
    pub(crate) committed_bytes: i128,
    /// Signed change in bytes occupied by allocated blocks. A negative value means usage fell.
    pub(crate) used_bytes: i128,
    /// Signed change in unused committed capacity, in bytes. A positive value means more
    /// committed space was unused at the current snapshot.
    pub(crate) wasted_bytes: i128,
}

#[derive(Clone, Copy, Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct AllocatorReportDelta {
    /// Changes in the data heap, measured from its aggregate totals at both snapshots.
    pub(crate) data_total: AllocStatsDelta,
    /// Changes in the backing heap, measured from its aggregate totals at both snapshots.
    pub(crate) backing_total: AllocStatsDelta,
}

#[derive(Default, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct ArenaSummary {
    /// Allocator statistics keyed by block size in bytes. JSON represents each key as a decimal string.
    size_classes: BTreeMap<u64, AllocStats>,
    /// Sum of the size-class rows in this summary, in bytes.
    total: AllocStats,
}

impl ArenaSummary {
    pub(crate) fn delta_since(&self, baseline: &ArenaSummary) -> AllocStatsDelta {
        self.total.delta_since(&baseline.total)
    }
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct ArenaSnapshot {
    /// Heap sampled by this arena summary, either data or backing.
    heap: HeapKind,
    /// Per-shard allocator summaries keyed by Dragonfly shard ID.
    threads: BTreeMap<u64, ArenaSummary>,
    /// Combined size classes and totals across the shards in threads. Use this summary once
    /// when calculating heap-wide usage.
    pub(crate) aggregate: ArenaSummary,
}

impl ArenaSnapshot {
    fn new(heap_kind: HeapKind) -> Self {
        Self {
            heap: heap_kind,
            threads: Default::default(),
            aggregate: Default::default(),
        }
    }

    fn concentrated_waste(&self) -> Option<Finding> {
        const MIN_CLASS_WASTE_BYTES: u64 = 1024 * 1024;

        let total_waste = self.aggregate.total.wasted_bytes;

        let top = rank_waste(&self.aggregate).into_iter().next()?;
        if top.wasted_bytes < MIN_CLASS_WASTE_BYTES
            || u128::from(top.wasted_bytes) * 2 < u128::from(total_waste)
        {
            return None;
        }

        let top_share = 100.0 * top.wasted_bytes as f64 / total_waste as f64;
        let heap = match self.heap {
            HeapKind::Data => "data",
            HeapKind::Backing => "backing",
        };
        Some(Finding {
            id: FindingId::AllocWasteDominatedByBlockSize,
            message: format!(
                "The {}-byte size class accounts for {top_share:.1}% of unused committed capacity \
                 in the {heap} heap ({} of {total_waste} bytes).",
                top.block_size_bytes, top.wasted_bytes
            ),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub(crate) struct AllocatorReport {
    /// Shard data heaps sampled by MEMORY ARENA SUMMARY.
    pub(crate) data: ArenaSnapshot,
    /// Shard threads’ mimalloc backing heaps sampled by MEMORY ARENA SUMMARY BACKING.
    pub(crate) backing: ArenaSnapshot,
}

impl AllocatorReport {
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            data: ArenaSnapshot::new(HeapKind::Data),
            backing: ArenaSnapshot::new(HeapKind::Backing),
        }
    }

    pub(crate) fn delta_since(&self, baseline: &AllocatorReport) -> AllocatorReportDelta {
        AllocatorReportDelta {
            data_total: self
                .data
                .aggregate
                .total
                .delta_since(&baseline.data.aggregate.total),
            backing_total: self
                .backing
                .aggregate
                .total
                .delta_since(&baseline.backing.aggregate.total),
        }
    }

    pub(crate) fn findings(&self) -> Vec<Finding> {
        [
            self.data.concentrated_waste(),
            self.backing.concentrated_waste(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

fn parse_alloc_stat(row: &str) -> anyhow::Result<(u64, AllocStats)> {
    let cols: Vec<_> = row.split_whitespace().collect();
    ensure!(cols.len() == 6, "Expected six colums in row {row}");

    let block_size = cols[0].parse()?;
    let alloc_stats = AllocStats::new(&cols)?;
    Ok((block_size, alloc_stats))
}

pub(crate) fn parse_arena_summary(input: &str, heap: HeapKind) -> anyhow::Result<ArenaSnapshot> {
    let mut arena_snapshot = ArenaSnapshot::new(heap);
    let mut seen_agg = false;

    let mut current_section: Option<ArenaSection> = None;

    for row in input.lines() {
        let row = row.trim();
        if row == "Arena statistics for machine:" {
            ensure!(!seen_agg, "duplicate machine section");
            current_section = Some(ArenaSection::Aggregate);
            continue;
        }

        if let Some(row) = row.strip_prefix("Arena statistics for thread ") {
            let thread_id = parse_thread_id(row)?;
            ensure!(
                !arena_snapshot.threads.contains_key(&thread_id),
                "duplicate thread id {thread_id}"
            );
            current_section = Some(ArenaSection::ThreadId(thread_id));
            arena_snapshot.threads.insert(thread_id, Default::default());
            continue;
        }

        if row.is_empty() {
            continue;
        }

        if row.starts_with("BlockSize") {
            continue;
        }

        if row.starts_with("Total:") {
            seen_agg = matches!(current_section, Some(ArenaSection::Aggregate));
            continue;
        }

        if row.starts_with("--- End mimalloc statistics") {
            break;
        }

        let (block_size, alloc_stats) = parse_alloc_stat(row)?;
        let entry =
            match current_section {
                None => bail!("Unexpected data row with no header"),
                Some(ArenaSection::Aggregate) => &mut arena_snapshot.aggregate,
                Some(ArenaSection::ThreadId(thread_id)) => arena_snapshot
                    .threads
                    .get_mut(&thread_id)
                    .ok_or_else(|| anyhow!("memory arena unexpected structure"))?,
            };

        ensure!(
            !entry.size_classes.contains_key(&block_size),
            "duplicate block size {block_size}"
        );
        entry.total.add(&alloc_stats);
        entry.size_classes.insert(block_size, alloc_stats);
    }

    ensure!(seen_agg, "Machine aggregate was never found in output");
    Ok(arena_snapshot)
}

fn parse_thread_id(row: &str) -> anyhow::Result<u64> {
    let thread_id = row.strip_suffix(':').context("unexpected thread id!")?;
    let thread_id = thread_id.parse()?;
    Ok(thread_id)
}

#[derive(serde::Serialize, schemars::JsonSchema)]
pub(crate) struct SizeClassWaste {
    pub(crate) block_size_bytes: u64,
    pub(crate) committed_bytes: u64,
    pub(crate) used_bytes: u64,
    pub(crate) wasted_bytes: u64,
    pub(crate) waste_percent: Option<f64>,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
pub(crate) struct ArenaSizeClassChange {
    pub(crate) block_size_bytes: u64,
    pub(crate) committed_bytes_delta: i128,
    pub(crate) used_bytes_delta: i128,
    pub(crate) wasted_bytes_delta: i128,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
pub(crate) struct ArenaComparison {
    pub(crate) committed_bytes_delta: i128,
    pub(crate) used_bytes_delta: i128,
    pub(crate) wasted_bytes_delta: i128,
    pub(crate) reserved_bytes_delta: i128,
    pub(crate) compared_size_class_count: usize,
    pub(crate) top_waste_increases: Vec<ArenaSizeClassChange>,
    pub(crate) waste_increase_class_count: usize,
    pub(crate) waste_increases_truncated: bool,
    pub(crate) top_waste_decreases: Vec<ArenaSizeClassChange>,
    pub(crate) waste_decrease_class_count: usize,
    pub(crate) waste_decreases_truncated: bool,
}

fn compare_arenas(before: &ArenaSnapshot, after: &ArenaSnapshot) -> ArenaComparison {
    let delta = |before: u64, after: u64| i128::from(after) - i128::from(before);
    let mut block_sizes = BTreeSet::new();
    block_sizes.extend(before.aggregate.size_classes.keys().copied());
    block_sizes.extend(after.aggregate.size_classes.keys().copied());

    let mut changes = Vec::with_capacity(block_sizes.len());
    for block_size_bytes in block_sizes.iter().copied() {
        // These are complete parsed maps, so a missing size class means zero stats.
        let before_stats = before
            .aggregate
            .size_classes
            .get(&block_size_bytes)
            .copied()
            .unwrap_or_default();
        let after_stats = after
            .aggregate
            .size_classes
            .get(&block_size_bytes)
            .copied()
            .unwrap_or_default();
        changes.push(ArenaSizeClassChange {
            block_size_bytes,
            committed_bytes_delta: delta(before_stats.committed_bytes, after_stats.committed_bytes),
            used_bytes_delta: delta(before_stats.used_bytes, after_stats.used_bytes),
            wasted_bytes_delta: delta(before_stats.wasted_bytes, after_stats.wasted_bytes),
        });
    }
    let (mut increases, mut decreases): (Vec<_>, Vec<_>) = changes
        .into_iter()
        .filter(|change| change.wasted_bytes_delta != 0)
        .partition(|change| change.wasted_bytes_delta > 0);
    increases.sort_unstable_by(|a, b| {
        b.wasted_bytes_delta
            .cmp(&a.wasted_bytes_delta)
            .then_with(|| a.block_size_bytes.cmp(&b.block_size_bytes))
    });
    decreases.sort_unstable_by(|a, b| {
        a.wasted_bytes_delta
            .cmp(&b.wasted_bytes_delta)
            .then_with(|| a.block_size_bytes.cmp(&b.block_size_bytes))
    });
    let waste_increase_class_count = increases.len();
    let waste_decrease_class_count = decreases.len();
    increases.truncate(5);
    decreases.truncate(5);

    ArenaComparison {
        committed_bytes_delta: delta(
            before.aggregate.total.committed_bytes,
            after.aggregate.total.committed_bytes,
        ),
        used_bytes_delta: delta(
            before.aggregate.total.used_bytes,
            after.aggregate.total.used_bytes,
        ),
        wasted_bytes_delta: delta(
            before.aggregate.total.wasted_bytes,
            after.aggregate.total.wasted_bytes,
        ),
        reserved_bytes_delta: delta(
            before.aggregate.total.reserved_bytes,
            after.aggregate.total.reserved_bytes,
        ),
        compared_size_class_count: block_sizes.len(),
        waste_increases_truncated: waste_increase_class_count > increases.len(),
        waste_decreases_truncated: waste_decrease_class_count > decreases.len(),
        top_waste_increases: increases,
        waste_increase_class_count,
        top_waste_decreases: decreases,
        waste_decrease_class_count,
    }
}

fn rank_waste(summary: &ArenaSummary) -> Vec<SizeClassWaste> {
    let mut size_class_waste: Vec<_> = summary
        .size_classes
        .iter()
        .filter(|(_, alloc_stats)| alloc_stats.wasted_bytes > 0)
        .map(|(block_size, alloc_stats)| {
            let waste_percent = if alloc_stats.committed_bytes == 0 {
                None
            } else {
                Some(100.0 * alloc_stats.wasted_bytes as f64 / alloc_stats.committed_bytes as f64)
            };
            SizeClassWaste {
                block_size_bytes: *block_size,
                committed_bytes: alloc_stats.committed_bytes,
                used_bytes: alloc_stats.used_bytes,
                wasted_bytes: alloc_stats.wasted_bytes,
                waste_percent,
            }
        })
        .collect();
    size_class_waste.sort_unstable_by(|a, b| {
        b.wasted_bytes
            .cmp(&a.wasted_bytes)
            .then_with(|| a.block_size_bytes.cmp(&b.block_size_bytes))
    });
    size_class_waste
}
