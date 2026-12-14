//! Bounded, disk-backed native data cache initialized before first render.
//!
//! Mirrors Electron's `dataCachePolicy.ts` / `electron/cache.ts` (200-entry and
//! 10 MiB payload budget, startup-critical eviction protection, per-prefix TTLs,
//! storage stats, and clear), stored in its own versioned `native-data-cache.json`
//! inside the app cache directory without migrating Electron's `data-cache.json`.
//!
//! Only explicitly approved, non-secret read models are stored here: never
//! tokens, headers, raw diffs, private review bodies, credentials, or saved
//! weather locations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cache_file;
use crate::config::{config_path, strip_bom};
use crate::finance;

/// The native cache file in [`cache_file::cache_dir`].
pub const FILE_NAME: &str = "native-data-cache.json";
const STAGING_PREFIX: &str = ".native-data-cache.";
/// Envelope schema version.
pub const SCHEMA_VERSION: u32 = 1;
/// Maximum persisted entries (`DATA_CACHE_ENTRY_LIMIT`).
pub const ENTRY_LIMIT: usize = 200;
/// Maximum sum of serialized entry payload bytes (`DATA_CACHE_BYTE_LIMIT`: 10 MiB).
pub const BYTE_LIMIT: usize = 10 * 1024 * 1024;
/// Hard ceiling on raw file bytes read from disk before JSON parsing (12 MiB).
pub const MAX_FILE_BYTES: u64 = 12 * 1024 * 1024;

const HOUR_MS: i64 = 60 * 60 * 1000;
const DAY_MS: i64 = 24 * HOUR_MS;

const STARTUP_PREFIXES: &[&str] = &[
    "pr:",
    "org-overview:",
    "org-repos:",
    "repo-counts:",
    "seen-prs:",
    "dashboard:active-prs:",
    "dashboard:command-center:",
];

const DETAIL_PREFIXES: &[&str] = &[
    "repo-commit:",
    "pr-files:",
    "pr-checks:",
    "repo-detail:",
    "repo-issue:",
    "user-activity:",
];

const LIST_PREFIXES: &[&str] = &[
    "repo-commits:",
    "repo-prs:",
    "repo-issues:",
    "org-members:",
    "org-teams:",
    "team-members:",
];

/// Summary shown in Settings > Advanced (`DataCacheStorageStats`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StorageStats {
    pub entry_count: usize,
    pub total_bytes: u64,
}

impl StorageStats {
    /// Electron's exact readout: `<n> entries · <formatted size>`.
    pub fn label(self) -> String {
        format!(
            "{} entries · {}",
            self.entry_count,
            format_bytes(self.total_bytes)
        )
    }
}

/// Format byte sizes exactly as `SettingsAdvanced.tsx` does.
pub fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    if bytes < 1024 * 1024 {
        return format!("{:.1} KiB", bytes as f64 / 1024.0);
    }
    format!("{:.2} MiB", bytes as f64 / (1024.0 * 1024.0))
}

/// A validated cached read model with its original fetch timestamp.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedValue<T> {
    pub data: T,
    pub fetched_at_ms: i64,
}

/// Cached dashboard active PR total.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedActivePrs {
    pub total: u64,
}

/// Explicitly approved, non-secret GitHub read models persisted to the native
/// disk data cache so startup and navigation render without a loading flash.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CachedGitHubRoute {
    Pulls {
        mode: crate::github::PrMode,
        items: Vec<crate::github::PullSummary>,
        truncated: bool,
    },
    Repositories {
        page: crate::github::Page<crate::github::RepositorySummary>,
    },
    Organization {
        overview: crate::github::OrganizationOverview,
    },
    Members {
        page: crate::github::Page<crate::github::UserSummary>,
    },
    Teams {
        page: crate::github::Page<crate::github::TeamSummary>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEnvelope {
    version: u32,
    entries: BTreeMap<String, StoredEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredEntry {
    data: Value,
    fetched_at: i64,
    schema_version: u32,
    last_accessed_at: i64,
    serialized_bytes: usize,
}

/// Whether `key` is prioritized over ordinary entries during LRU eviction.
pub fn is_startup_critical(key: &str) -> bool {
    STARTUP_PREFIXES
        .iter()
        .any(|prefix| key.starts_with(prefix))
}

/// Entry lifetime in milliseconds (`getCacheTtlMs`).
pub fn ttl_ms(key: &str) -> i64 {
    if DETAIL_PREFIXES.iter().any(|prefix| key.starts_with(prefix)) {
        return DAY_MS;
    }
    if LIST_PREFIXES.iter().any(|prefix| key.starts_with(prefix)) {
        return 3 * DAY_MS;
    }
    if key.starts_with("seen-prs:") {
        return 30 * DAY_MS;
    }
    7 * DAY_MS
}

fn serialized_len(data: &Value) -> Option<usize> {
    serde_json::to_string(data).ok().map(|s| s.len())
}

fn normalize_entry(key: &str, entry: StoredEntry, now_ms: i64) -> Option<StoredEntry> {
    if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
        return None;
    }
    if entry.schema_version != SCHEMA_VERSION {
        return None;
    }
    let age = now_ms.checked_sub(entry.fetched_at)?;
    if !(0..ttl_ms(key)).contains(&age) {
        return None;
    }
    let bytes = serialized_len(&entry.data)?;
    if bytes > BYTE_LIMIT {
        return None;
    }
    let last_accessed_at =
        if entry.last_accessed_at >= entry.fetched_at && entry.last_accessed_at <= now_ms {
            entry.last_accessed_at
        } else {
            entry.fetched_at
        };
    Some(StoredEntry {
        data: entry.data,
        fetched_at: entry.fetched_at,
        schema_version: SCHEMA_VERSION,
        last_accessed_at,
        serialized_bytes: bytes,
    })
}

fn normalize_and_prune(
    raw: BTreeMap<String, StoredEntry>,
    now_ms: i64,
    entry_limit: usize,
    byte_limit: usize,
) -> (BTreeMap<String, StoredEntry>, bool) {
    let original_len = raw.len();
    let mut changed = false;
    let mut entries = BTreeMap::new();
    for (key, entry) in raw {
        let orig_bytes = entry.serialized_bytes;
        let orig_accessed = entry.last_accessed_at;
        if let Some(normalized) = normalize_entry(&key, entry, now_ms) {
            if normalized.serialized_bytes != orig_bytes
                || normalized.last_accessed_at != orig_accessed
            {
                changed = true;
            }
            entries.insert(key, normalized);
        } else {
            changed = true;
        }
    }
    if entries.len() != original_len {
        changed = true;
    }

    let mut total_bytes: usize = entries.values().map(|e| e.serialized_bytes).sum();
    if entries.len() > entry_limit || total_bytes > byte_limit {
        let mut order: Vec<(String, bool, i64, i64)> = entries
            .iter()
            .map(|(k, e)| {
                (
                    k.clone(),
                    is_startup_critical(k),
                    e.last_accessed_at,
                    e.fetched_at,
                )
            })
            .collect();
        order.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
                .then_with(|| a.0.cmp(&b.0))
        });
        for (key, _, _, _) in order {
            if entries.len() <= entry_limit && total_bytes <= byte_limit {
                break;
            }
            if let Some(removed) = entries.remove(&key) {
                total_bytes = total_bytes.saturating_sub(removed.serialized_bytes);
                changed = true;
            }
        }
    }
    (entries, changed)
}

/// Ticket-ordered disk writer so slow earlier saves can never replace a newer
/// snapshot or resurrect a cleared cache.
#[derive(Default)]
struct DiskWriter {
    issued: AtomicU64,
    applied: Mutex<u64>,
}

impl DiskWriter {
    fn ticket(&self) -> u64 {
        self.issued.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn write(&self, ticket: u64, path: &Path, body: &[u8]) -> Result<(), cache_file::WriteError> {
        let mut applied = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        if ticket <= *applied {
            return Ok(());
        }
        *applied = ticket;
        cache_file::write_atomic(path, STAGING_PREFIX, body)
    }

    fn clear(&self, path: &Path) -> std::io::Result<()> {
        let ticket = self.ticket();
        let mut applied = self.applied.lock().unwrap_or_else(PoisonError::into_inner);
        if ticket <= *applied {
            return Ok(());
        }
        *applied = ticket;
        cache_file::remove_regular(path)
    }
}

/// A staged, ticket-ordered disk write that can be committed off the UI thread.
pub struct DiskWrite {
    writer: Arc<DiskWriter>,
    ticket: u64,
    path: PathBuf,
    body: Vec<u8>,
}

impl DiskWrite {
    /// Execute the write unless a newer save or clear has already run.
    pub fn commit(self) -> Result<(), cache_file::WriteError> {
        self.writer.write(self.ticket, &self.path, &self.body)
    }
}

struct CacheState {
    entries: BTreeMap<String, StoredEntry>,
    clear_generation: u64,
    entry_limit: usize,
    byte_limit: usize,
}

/// Process-wide disk-backed data cache.
pub struct DataCache {
    path: Option<PathBuf>,
    state: Mutex<CacheState>,
    writer: Arc<DiskWriter>,
}

impl DataCache {
    /// Resolve the native data cache path, returning `None` when a fixture
    /// environment is active without an explicit `BUDDY_CACHE_DIR` or when
    /// `config.json` overlaps the cache directory.
    pub fn path() -> Option<PathBuf> {
        if cache_file::is_fixture_environment()
            && std::env::var_os(cache_file::CACHE_DIR_ENV).is_none()
        {
            return None;
        }
        cache_file::path_in(
            &cache_file::cache_dir()?,
            FILE_NAME,
            config_path().ok().as_deref(),
        )
    }

    /// Initialize synchronously from disk before first render.
    pub fn init() -> Self {
        let now_ms = jiff::Timestamp::now().as_millisecond();
        Self::open(Self::path(), now_ms)
    }

    /// Open (or create lazily on first write) a cache at `path`, pruning stale
    /// or invalid entries synchronously.
    pub fn open(path: Option<PathBuf>, now_ms: i64) -> Self {
        Self::open_with_limits(path, now_ms, ENTRY_LIMIT, BYTE_LIMIT)
    }

    fn open_with_limits(
        path: Option<PathBuf>,
        now_ms: i64,
        entry_limit: usize,
        byte_limit: usize,
    ) -> Self {
        let writer = Arc::new(DiskWriter::default());
        let entries = match &path {
            Some(path) => Self::load_from_disk(path, now_ms, entry_limit, byte_limit, &writer),
            None => BTreeMap::new(),
        };
        Self {
            path,
            state: Mutex::new(CacheState {
                entries,
                clear_generation: 0,
                entry_limit,
                byte_limit,
            }),
            writer,
        }
    }

    /// An in-memory-only cache with no disk file (tests).
    pub fn in_memory() -> Self {
        Self::open(None, jiff::Timestamp::now().as_millisecond())
    }

    fn load_from_disk(
        path: &Path,
        now_ms: i64,
        entry_limit: usize,
        byte_limit: usize,
        writer: &DiskWriter,
    ) -> BTreeMap<String, StoredEntry> {
        let Some(bytes) = cache_file::read_bounded(path, MAX_FILE_BYTES) else {
            return BTreeMap::new();
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return BTreeMap::new();
        };
        let Ok(envelope) = serde_json::from_str::<StoredEnvelope>(strip_bom(text)) else {
            return BTreeMap::new();
        };
        if envelope.version != SCHEMA_VERSION {
            return BTreeMap::new();
        }
        let (entries, changed) =
            normalize_and_prune(envelope.entries, now_ms, entry_limit, byte_limit);
        if changed
            && let Ok(body) = serde_json::to_vec(&StoredEnvelope {
                version: SCHEMA_VERSION,
                entries: entries.clone(),
            })
        {
            let ticket = writer.ticket();
            if let Err(err) = writer.write(ticket, path, &body) {
                log::warn!("native data cache pruning could not be persisted: {err}");
            }
        }
        entries
    }

    /// Monotonic generation bumped on every [`clear`](Self::clear). Callers
    /// capture this before starting async fetches so pre-clear responses cannot
    /// repopulate the cache after a clear.
    pub fn clear_generation(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear_generation
    }

    /// Read a fresh, validated entry for `key` and update its access time.
    pub fn get<T: DeserializeOwned>(&self, key: &str, now_ms: i64) -> Option<CachedValue<T>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = state.entries.get_mut(key)?;
        let age = now_ms.checked_sub(entry.fetched_at)?;
        if !(0..ttl_ms(key)).contains(&age) {
            state.entries.remove(key);
            return None;
        }
        if now_ms > entry.last_accessed_at {
            entry.last_accessed_at = now_ms;
        }
        let fetched_at_ms = entry.fetched_at;
        let data = serde_json::from_value::<T>(entry.data.clone()).ok()?;
        Some(CachedValue {
            data,
            fetched_at_ms,
        })
    }

    /// Store `value` under `key` if `expected_generation` still matches
    /// [`clear_generation`](Self::clear_generation), returning an optional
    /// [`DiskWrite`] to commit off the UI thread.
    pub fn put<T: Serialize>(
        &self,
        expected_generation: u64,
        key: impl Into<String>,
        value: &T,
        now_ms: i64,
    ) -> Option<DiskWrite> {
        let key = key.into();
        if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
            return None;
        }
        let data = serde_json::to_value(value).ok()?;
        let bytes = serialized_len(&data)?;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.clear_generation != expected_generation || bytes > state.byte_limit {
            return None;
        }
        state.entries.insert(
            key,
            StoredEntry {
                data,
                fetched_at: now_ms,
                schema_version: SCHEMA_VERSION,
                last_accessed_at: now_ms,
                serialized_bytes: bytes,
            },
        );
        let entry_limit = state.entry_limit;
        let byte_limit = state.byte_limit;
        let taken = std::mem::take(&mut state.entries);
        let (pruned, _) = normalize_and_prune(taken, now_ms, entry_limit, byte_limit);
        state.entries = pruned;
        self.stage_write(&state)
    }

    /// Remove every entry whose key starts with one of `prefixes`, returning a
    /// [`DiskWrite`] if anything was removed.
    pub fn invalidate_prefixes(&self, prefixes: &[&str]) -> Option<DiskWrite> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let before = state.entries.len();
        state
            .entries
            .retain(|key, _| !prefixes.iter().any(|prefix| key.starts_with(prefix)));
        if state.entries.len() == before {
            return None;
        }
        self.stage_write(&state)
    }

    /// Remove every cached GitHub/dashboard entry tied to `account_key` and
    /// persist the removal synchronously (used from background I/O threads on
    /// GitHub writes, including uncertain writes).
    pub fn invalidate_account_sync(&self, account_key: &str) {
        let pr_prefix = format!("pr:{account_key}:");
        let repos_prefix = format!("org-repos:{account_key}");
        let overview_prefix = format!("org-overview:{account_key}");
        let members_prefix = format!("org-members:{account_key}");
        let teams_prefix = format!("org-teams:{account_key}");
        let prefixes = [
            pr_prefix.as_str(),
            repos_prefix.as_str(),
            overview_prefix.as_str(),
            members_prefix.as_str(),
            teams_prefix.as_str(),
            "dashboard:active-prs:",
        ];
        if let Some(write) = self.invalidate_prefixes(&prefixes)
            && let Err(err) = write.commit()
        {
            log::warn!("native data cache invalidation could not be persisted: {err}");
        }
    }

    /// Drop all in-memory entries, bump [`clear_generation`](Self::clear_generation),
    /// supersede any pending disk writes, and delete `native-data-cache.json`.
    pub fn clear(&self) -> Result<(), String> {
        {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.clear_generation = state.clear_generation.wrapping_add(1);
            state.entries.clear();
        }
        match &self.path {
            Some(path) => self.writer.clear(path).map_err(|err| {
                log::warn!("native data cache was not cleared: {err}");
                format!("The saved native data cache could not be deleted ({err}).")
            }),
            None => Ok(()),
        }
    }

    /// Validated storage stats across `native-data-cache.json` and, when
    /// provided and not cleared this session, `finance-quotes.json` (counted as
    /// one snapshot).
    pub fn stats(&self, finance_path: Option<&Path>, now_ms: i64) -> StorageStats {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let entry_limit = state.entry_limit;
        let byte_limit = state.byte_limit;
        let taken = std::mem::take(&mut state.entries);
        let (pruned, _) = normalize_and_prune(taken, now_ms, entry_limit, byte_limit);
        state.entries = pruned;
        let mut entry_count = state.entries.len();
        let mut total_bytes: u64 = state
            .entries
            .values()
            .map(|entry| entry.serialized_bytes as u64)
            .sum();
        drop(state);

        if let Some(finance_path) = finance_path
            && !finance::cache::Writer::shared(finance_path).cleared()
            && let Some(finance_bytes) = finance::cache::cached_bytes(finance_path, now_ms)
        {
            entry_count += 1;
            total_bytes = total_bytes.saturating_add(finance_bytes as u64);
        }

        StorageStats {
            entry_count,
            total_bytes,
        }
    }

    fn stage_write(&self, state: &CacheState) -> Option<DiskWrite> {
        let path = self.path.clone()?;
        let body = serde_json::to_vec(&StoredEnvelope {
            version: SCHEMA_VERSION,
            entries: state.entries.clone(),
        })
        .ok()?;
        let ticket = self.writer.ticket();
        Some(DiskWrite {
            writer: self.writer.clone(),
            ticket,
            path,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finance::QuoteData;
    use serde_json::json;

    const NOW: i64 = 1_760_000_000_000;

    #[test]
    fn format_bytes_matches_electron_settings_advanced() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1024), "1.0 KiB");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(format_bytes(1024 * 1024), "1.00 MiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 + 512 * 1024), "2.50 MiB");
        assert_eq!(
            StorageStats {
                entry_count: 3,
                total_bytes: 2048,
            }
            .label(),
            "3 entries · 2.0 KiB"
        );
    }

    #[test]
    fn persists_reloads_and_protects_startup_entries_under_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open_with_limits(Some(path.clone()), NOW, 2, BYTE_LIMIT);
        let generation = cache.clear_generation();

        cache
            .put(generation, "pr:org/user:my-prs", &json!({"count": 5}), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(
                generation,
                "org-members:org/user",
                &json!(["alice"]),
                NOW + 10,
            )
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(generation, "org-teams:org/user", &json!(["core"]), NOW + 20)
            .unwrap()
            .commit()
            .unwrap();

        // Startup-critical `pr:` survives even though it was older than `org-members:`.
        let reopened = DataCache::open_with_limits(Some(path), NOW + 30, 2, BYTE_LIMIT);
        assert!(
            reopened
                .get::<Value>("pr:org/user:my-prs", NOW + 30)
                .is_some()
        );
        assert!(
            reopened
                .get::<Value>("org-members:org/user", NOW + 30)
                .is_none()
        );
        assert!(
            reopened
                .get::<Value>("org-teams:org/user", NOW + 30)
                .is_some()
        );
        let stats = reopened.stats(None, NOW + 30);
        assert_eq!(stats.entry_count, 2);
        assert!(stats.total_bytes > 0);
    }

    #[test]
    fn byte_budget_and_recomputed_sizes_ignore_forged_metadata() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let forged = json!({
            "version": SCHEMA_VERSION,
            "entries": {
                "pr:org/user:my-prs": {
                    "data": {"payload": "x".repeat(60)},
                    "fetchedAt": NOW,
                    "schemaVersion": SCHEMA_VERSION,
                    "lastAccessedAt": NOW,
                    "serializedBytes": 1
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&forged).unwrap()).unwrap();

        let reopened = DataCache::open(Some(path), NOW + 1_000);
        let stats = reopened.stats(None, NOW + 1_000);
        assert_eq!(stats.entry_count, 1);
        assert!(
            stats.total_bytes > 60,
            "stored byte count must be recomputed"
        );
    }

    #[test]
    fn expired_future_wrong_version_and_corrupt_files_are_ignored() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let doc = json!({
            "version": SCHEMA_VERSION,
            "entries": {
                "org-members:expired": {
                    "data": [1],
                    "fetchedAt": NOW - 4 * DAY_MS,
                    "schemaVersion": SCHEMA_VERSION,
                    "lastAccessedAt": NOW - 4 * DAY_MS,
                    "serializedBytes": 3
                },
                "pr:future": {
                    "data": [2],
                    "fetchedAt": NOW + 10_000,
                    "schemaVersion": SCHEMA_VERSION,
                    "lastAccessedAt": NOW + 10_000,
                    "serializedBytes": 3
                },
                "pr:valid": {
                    "data": [3],
                    "fetchedAt": NOW - HOUR_MS,
                    "schemaVersion": SCHEMA_VERSION,
                    "lastAccessedAt": NOW - HOUR_MS,
                    "serializedBytes": 3
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();

        let cache = DataCache::open(Some(path.clone()), NOW);
        assert!(cache.get::<Value>("org-members:expired", NOW).is_none());
        assert!(cache.get::<Value>("pr:future", NOW).is_none());
        assert_eq!(
            cache.get::<Value>("pr:valid", NOW).unwrap().data,
            json!([3])
        );

        std::fs::write(&path, b"{not valid json").unwrap();
        let corrupt = DataCache::open(Some(path.clone()), NOW);
        assert_eq!(corrupt.stats(None, NOW).entry_count, 0);

        std::fs::write(&path, br#"{"version":99,"entries":{}}"#).unwrap();
        let wrong_version = DataCache::open(Some(path), NOW);
        assert_eq!(wrong_version.stats(None, NOW).entry_count, 0);
    }

    #[test]
    fn clear_supersedes_pending_writes_and_blocks_pre_clear_generation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let gen_before = cache.clear_generation();
        let stale_write = cache
            .put(gen_before, "pr:org/user:my-prs", &json!({"n": 1}), NOW)
            .unwrap();

        // Clear runs BEFORE the slow background write reaches disk.
        cache.clear().unwrap();
        assert_eq!(cache.stats(None, NOW).entry_count, 0);

        // The staged pre-clear write is superseded and must NOT recreate the file.
        stale_write.commit().unwrap();
        assert!(!path.exists());

        // A late in-flight fetch using gen_before is also dropped.
        assert!(
            cache
                .put(gen_before, "pr:org/user:my-prs", &json!({"n": 2}), NOW + 1)
                .is_none()
        );
        assert_eq!(cache.stats(None, NOW + 1).entry_count, 0);
    }

    #[test]
    fn invalidate_account_removes_only_matching_account_and_active_prs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();
        cache
            .put(generation, "pr:org/alice:my-prs:d7", &json!(1), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(generation, "pr:org/bob:my-prs:d7", &json!(2), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(generation, "dashboard:active-prs:fp", &json!(3), NOW)
            .unwrap()
            .commit()
            .unwrap();

        cache.invalidate_account_sync("org/alice");
        let reopened = DataCache::open(Some(path), NOW + 10);
        assert!(
            reopened
                .get::<Value>("pr:org/alice:my-prs:d7", NOW + 10)
                .is_none()
        );
        assert!(
            reopened
                .get::<Value>("dashboard:active-prs:fp", NOW + 10)
                .is_none()
        );
        assert_eq!(
            reopened
                .get::<Value>("pr:org/bob:my-prs:d7", NOW + 10)
                .unwrap()
                .data,
            json!(2)
        );
    }

    #[test]
    fn stats_include_valid_finance_snapshot_and_drop_it_when_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let data_path = dir.path().join(FILE_NAME);
        let finance_path = dir.path().join(finance::cache::FILE_NAME);
        let cache = DataCache::open(Some(data_path), NOW);
        let generation = cache.clear_generation();
        cache
            .put(
                generation,
                "dashboard:active-prs:fp",
                &json!({"total": 4}),
                NOW,
            )
            .unwrap()
            .commit()
            .unwrap();
        finance::cache::save(
            &finance_path,
            &["AAPL".into()],
            &[QuoteData {
                symbol: "AAPL".into(),
                name: "Apple".into(),
                price: 200.0,
                change: 1.0,
                change_percent: 0.5,
                previous_close: 199.0,
                market_open: true,
            }],
            NOW,
        )
        .unwrap();

        let combined = cache.stats(Some(&finance_path), NOW + 1000);
        assert_eq!(combined.entry_count, 2);
        let without_finance = cache.stats(None, NOW + 1000);
        assert_eq!(without_finance.entry_count, 1);
        assert!(combined.total_bytes > without_finance.total_bytes);

        finance::cache::Writer::shared(&finance_path)
            .clear(&finance_path)
            .unwrap();
        let after_finance_clear = cache.stats(Some(&finance_path), NOW + 1000);
        assert_eq!(after_finance_clear.entry_count, 1);
        assert_eq!(after_finance_clear.total_bytes, without_finance.total_bytes);
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_and_writes_owner_only_permissions() {
        use std::os::unix::fs::{PermissionsExt as _, symlink};

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();
        cache
            .put(generation, "pr:org/user:my-prs", &json!(1), NOW)
            .unwrap()
            .commit()
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Replace target with symlink: clear must refuse and leave target untouched.
        let target = dir.path().join("outside.txt");
        std::fs::write(&target, b"keep").unwrap();
        std::fs::remove_file(&path).unwrap();
        symlink(&target, &path).unwrap();

        assert!(cache.clear().is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
    }

    #[test]
    fn refuses_cache_dir_overlapping_config_and_rejects_tampered_github_models() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(&config, "{}").unwrap();
        assert!(
            crate::cache_file::path_in(dir.path(), FILE_NAME, Some(&config)).is_none(),
            "cache directory must never overlap config.json"
        );

        let cache = DataCache::in_memory();
        let generation = cache.clear_generation();
        // Tampered RepositoryRef / PullRef / UserSummary URL / PageCursor must fail deserialize.
        cache.put(
            generation,
            "org-members:org/user",
            &json!({"items": [{"login": "alice", "name": null, "kind": "User", "url": "javascript:alert(1)"}], "next": null, "truncated": false}),
            NOW,
        );
        assert!(
            cache
                .get::<crate::github::Page<crate::github::UserSummary>>("org-members:org/user", NOW)
                .is_none()
        );
        cache.put(
            generation,
            "pr:org/user:my-prs:d7",
            &json!({"target": {"repository": {"owner": "../bad", "name": "repo"}, "number": 1}}),
            NOW,
        );
        assert!(
            cache
                .get::<crate::github::PullSummary>("pr:org/user:my-prs:d7", NOW)
                .is_none()
        );

        // PullSummary.body must never be serialized to the disk cache.
        let pull = crate::github::PullSummary {
            target: crate::github::PullRef::new(
                crate::github::RepositoryRef::new("org", "repo").unwrap(),
                42,
            )
            .unwrap(),
            repository_id: Some(99),
            title: "Safe title".into(),
            author: "octo".into(),
            body: Some("SECRET PRIVATE BODY".into()),
            state: "OPEN".into(),
            created_at: "2026-12-01T00:00:00Z".into(),
            updated_at: "2026-12-02T00:00:00Z".into(),
            merged_at: None,
            head_branch: "feat".into(),
            base_branch: "main".into(),
            head_sha: "a".repeat(40),
            draft: false,
            i_approved: false,
            approval_count: Some(0),
            review_decision: None,
            thread_count: 0,
            changed_files: 1,
        };
        let encoded = serde_json::to_string(&pull).unwrap();
        assert!(!encoded.contains("SECRET PRIVATE BODY"));
    }
}
