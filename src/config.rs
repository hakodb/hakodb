use std::collections::HashSet;

/// Which triggers flush an Interval-mode WAL batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitTriggerMode {
    /// Count + size + elapsed (the historical default).
    Legacy,
    /// Clock only, with an emergency buffer cap. Changing the interval must
    /// never switch this implicitly.
    StrictTime,
}

/// When writes become durable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurabilityMode {
    /// fsync on every commit.
    Always,
    /// fsync on a time/size/count interval.
    Interval,
    /// Only on explicit [`crate::engine::Hako::flush`].
    Manual,
    /// fsync when the current transaction commits.
    OnCommit,
}

/// Engine configuration passed to [`crate::engine::Hako::open`].
#[derive(Debug, Clone)]
pub struct HakoConfig {
    /// Write new documents in the field-id format. Default false keeps on-disk
    /// bytes identical until explicitly enabled. Since v0.24.1 the writer emits
    /// `VERSION 7` (u16 ids); readers accept v5, v6 (v0.24.0) and v7.
    ///
    /// **Forward-only compatibility**: documents written with this flag on are
    /// readable by v0.24.1+, but NOT by v0.24.0 (which only understands v5/v6).
    /// Do not enable it if you might need to roll back to v0.24.0.
    pub doc_format_v6: bool,
    /// Enable the dense columnar sidecar for projected residual scans (#337).
    /// Default false: derived, rebuildable state only - no document format,
    /// planner, or public API change. When it is off, or the sidecar is stale,
    /// execution uses the existing pointer path, so enabling it can never
    /// change query results.
    pub columnar_sidecar: bool,
    pub mmap_size: usize,
    pub page_size: usize,
    pub page_cache_capacity: usize,
    pub query_workers: usize,
    pub auto_compaction_threshold_bytes: usize,
    pub durability_mode: DurabilityMode,
    pub commit_trigger_mode: CommitTriggerMode,
    pub group_commit_max_ops: usize,
    /// Group-commit time window in ms (Interval mode): an append flushes
    /// when this long passed since the last flush. Default 5. Cluster
    /// use-case (hakocluster): per-instance intervals (+ staggered starts)
    /// spread fsync storms. Clamped to 1..=30_000 at open — larger would
    /// approach Manual durability without saying so (unbounded loss
    /// window); use Manual + explicit flush if you really mean it.
    ///
    /// Trigger mode is controlled explicitly by `commit_trigger_mode`;
    /// changing this value never changes which triggers fire.
    pub group_commit_interval_ms: u64,
    pub encryption_key: Option<String>,
    pub encrypted_cols: Option<HashSet<String>>,
    pub enable_audit_log: bool,
    pub audit_log_path: Option<String>,
    pub max_inlined_memory_bytes: usize,
    pub use_compression: bool,
    pub compression_level: i32,
pub value_blob_threshold_bytes: usize,
pub replication_collections: Option<Vec<String>>,
/// WAL headroom reservation in bytes (default 4MB since v0.8.18).
/// Honored by Always/OnCommit only: preallocated ahead of the write position
/// so steady-state appends never extend the file (fewer tiny extensions =>
/// less fragmentation => cheaper per-commit fsync on durable modes).
/// Interval (batched, rare syncs) and Manual (never syncs mid-session) skip
/// it — their files grow exactly with the data, no phantom size. Sparse:
/// consumes no disk until written on filesystems with sparse-file support
/// (ext4/xfs/APFS); NTFS allocates set_len extensions as real clusters, so
/// keep the knob small there. Measured: no delta on fast local
/// disks (v0.7.12 A/B), but decisive on cloud disks with slow
/// file-growth metadata — Codespace Always singles went 1417us to
/// 855us wal phase with 16MB reserved, and 2MB performs identically
/// (782us) while no-reserve never broke 800 across 5-6 runs. The effect
/// is presence-not-size, so 4MB covers typical runs for ~4MB logical
/// size (internal collections still skip it). Override per workload
/// with `--wal-reserve-mb` (benchmark) / `hk_config_set_wal_reserve_bytes`.
/// Re-measured after the single-write flush fix (local Windows, fast disk,
/// --no-maintenance, 3 runs/arm): no reserve delta locally, consistent
/// with v0.7.12 — the Codespace figures above are cloud-disk-specific
/// (and predate the flush fix, so were measured at 2x WAL bytes).
/// Ignored for Interval/Manual.
pub wal_reserve_bytes: u64,
/// Background maintenance (5s system tick: checkpoint, compaction,
/// tombstone purge, index snapshots). Disable for deterministic
/// benchmarking or hard latency bounds — the engine stays correct
/// (writes/reads never depend on it), but the WAL/blob files grow until
/// re-enabled and maintenance runs. Default true.
pub background_maintenance: bool,
/// Extra sync-excluded collection names for this deployment, merged over
/// the builtin `SYNC_EXCLUDED_COLLECTIONS`. Sync is opt-OUT, not opt-in:
/// every collection on disk (including `_`-hidden ones) replicates unless
/// it is excluded here or builtin-excluded. Use this to pin down server
/// planes (e.g. cloudserver declares its room/user/group stores here so
/// the guarantee never depends on naming conventions). Default empty.
pub sync_excluded: Vec<String>,
/// Archive-group collections, skipped at recovery until touched: exact
/// names plus trailing-`*` prefixes (e.g. `archive_2023*`). A matching
/// on-disk collection is not opened, WAL-replayed, indexed or
/// backfilled at startup — the dir merely existing suffices — and it is
/// withheld from sync until loaded. First touch (`get`, `put`, explicit
/// `load_collection`, ...) opens + replays + backfills it fully.
/// Default empty (everything eager, legacy behavior).
pub lazy_collections: Vec<String>,
/// Soft-delete retention (#177): how long a soft-deleted doc's payload
/// stays restoreable in `__hako_softdel` before the sweeper purges it.
/// 0 disables retention: `delete` degrades to the legacy tombstone-only
/// shape (force-equivalent).
pub soft_delete_retention_secs: u64,
/// Sweeper cadence in seconds on the maintenance tick. 0 disables
/// background sweeping (explicit `sweep_now` still works).
pub soft_delete_sweep_interval_secs: u64,
/// Retention budget: oldest records evicted first once the queue's
/// estimated bytes exceed this.
pub soft_delete_max_bytes: u64,
/// Retention budget: record count.
pub soft_delete_max_count: u64,
}

impl Default for HakoConfig {
    fn default() -> Self {
        Self {
            doc_format_v6: false,
            columnar_sidecar: false,
            mmap_size: 256 * 1024 * 1024,
            page_size: 4096,
            page_cache_capacity: 8192,
            query_workers: 4,
            auto_compaction_threshold_bytes: 8 * 1024 * 1024,
            durability_mode: DurabilityMode::Interval,
            commit_trigger_mode: CommitTriggerMode::Legacy,
            group_commit_max_ops: 128,
            group_commit_interval_ms: DEFAULT_GROUP_COMMIT_INTERVAL_MS,
            encryption_key: None,
            encrypted_cols: None,
            enable_audit_log: false,
            audit_log_path: None,
            max_inlined_memory_bytes: 64 * 1024 * 1024, // 64MB Default
            use_compression: false, // Disabled by default
            compression_level: 3,
value_blob_threshold_bytes: 16 * 1024,
replication_collections: None,
wal_reserve_bytes: 4 * 1024 * 1024,
    background_maintenance: true,
    sync_excluded: Vec::new(),
    lazy_collections: Vec::new(),
    soft_delete_retention_secs: 86400,
    soft_delete_sweep_interval_secs: 300,
    soft_delete_max_bytes: 64 * 1024 * 1024,
    soft_delete_max_count: 1_000_000,
        }
    }
}

/// Default group-commit window (legacy triple-trigger behavior).
pub const DEFAULT_GROUP_COMMIT_INTERVAL_MS: u64 = 5;

/// Clamp for `group_commit_interval_ms` (see field docs). Pure for testing.
pub fn clamp_group_commit_interval_ms(ms: u64) -> u64 {
    ms.clamp(1, 30_000)
}

/// True when `name` matches the lazy archive group: an exact entry, or
/// a trailing-`*` entry as a plain prefix (`archive_*` matches
/// `archive_2023` and `archiveX`, but not `other`).
pub fn lazy_pattern_match(patterns: &[String], name: &str) -> bool {
    patterns.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => p == name,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_clamp_bounds() {
        assert_eq!(clamp_group_commit_interval_ms(0), 1);
        assert_eq!(clamp_group_commit_interval_ms(1), 1);
        assert_eq!(clamp_group_commit_interval_ms(5), 5);
        assert_eq!(clamp_group_commit_interval_ms(30_000), 30_000);
        // Unbounded windows approach Manual without saying so: capped.
        assert_eq!(clamp_group_commit_interval_ms(999_999), 30_000);
        assert_eq!(HakoConfig::default().group_commit_interval_ms, DEFAULT_GROUP_COMMIT_INTERVAL_MS);
    }

    #[test]
    fn lazy_pattern_match_exact_and_prefix() {
        let pats = vec!["archive_2023".to_string(), "cold_*".to_string()];
        assert!(lazy_pattern_match(&pats, "archive_2023"));
        assert!(!lazy_pattern_match(&pats, "archive_2024"));
        assert!(lazy_pattern_match(&pats, "cold_storage"));
        assert!(!lazy_pattern_match(&pats, "hot"));
        assert!(!lazy_pattern_match(&[], "archive_2023"));
    }
}
