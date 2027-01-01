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
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::cache_file;
use crate::config::{ConfigError, config_path, strip_bom};
use crate::file_lock;
use crate::finance;

/// The native cache file in [`cache_file::cache_dir`].
pub const FILE_NAME: &str = "native-data-cache.json";
const STAGING_PREFIX: &str = ".native-data-cache.";
const LOCK_FILE_NAME: &str = ".native-data-cache.lock";
const EPOCH_FILE_NAME: &str = ".native-data-cache.epoch";
const EPOCH_STAGING_PREFIX: &str = ".native-data-cache-epoch.";
/// Envelope schema version.
pub const SCHEMA_VERSION: u32 = 1;
/// Maximum persisted entries (`DATA_CACHE_ENTRY_LIMIT`).
pub const ENTRY_LIMIT: usize = 200;
/// Maximum sum of serialized entry payload bytes (`DATA_CACHE_BYTE_LIMIT`: 10 MiB).
pub const BYTE_LIMIT: usize = 10 * 1024 * 1024;
/// Hard ceiling on raw file bytes read from disk before JSON parsing (12 MiB).
pub const MAX_FILE_BYTES: u64 = 12 * 1024 * 1024;
/// Maximum allowed cache key length in bytes.
pub const MAX_KEY_LEN: usize = 512;

const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;
/// Weather forecast cache TTL (`useWeather.ts`: 30 minutes).
pub const WEATHER_TTL_MS: i64 = 30 * MINUTE_MS;
/// Pollen forecast cache TTL (`usePollen.ts`: 2 hours).
pub const POLLEN_TTL_MS: i64 = 2 * HOUR_MS;

const STARTUP_PREFIXES: &[&str] = &[
    "pr:",
    "org-overview:",
    "org-repos:",
    "repo-counts:",
    "seen-prs:",
    "tempo:accountId:",
    "dashboard:active-prs:",
    "dashboard:command-center:",
    "dashboard:weather:",
    "dashboard:pollen:",
];

const DETAIL_PREFIXES: &[&str] = &[
    "repo-commit:",
    "pr-files:",
    "tempo:issue:",
    "tempo:capex:",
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

/// Persisted weather forecast without the user's saved location label or coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedWeather {
    pub temperature: i32,
    pub temperature_unit: String,
    pub weather_code: u16,
    pub description: String,
    pub humidity: u8,
    pub wind_speed: i32,
    pub high: i32,
    pub low: i32,
    pub forecast: Vec<crate::weather::ForecastDay>,
}

impl CachedWeather {
    pub fn from_weather(weather: &crate::weather::WeatherData) -> Self {
        Self {
            temperature: weather.temperature,
            temperature_unit: weather.temperature_unit.clone(),
            weather_code: weather.weather_code,
            description: weather.description.clone(),
            humidity: weather.humidity,
            wind_speed: weather.wind_speed,
            high: weather.high,
            low: weather.low,
            forecast: weather.forecast.clone(),
        }
    }

    pub fn into_weather(self, location_name: String) -> crate::weather::WeatherData {
        crate::weather::WeatherData {
            temperature: self.temperature,
            temperature_unit: self.temperature_unit,
            weather_code: self.weather_code,
            description: self.description,
            humidity: self.humidity,
            wind_speed: self.wind_speed,
            high: self.high,
            low: self.low,
            location_name,
            forecast: self.forecast,
        }
    }
}

/// Persisted repository open issue/PR counts (`repo-counts:<account>:<repo>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CachedRepoCounts {
    pub open_issues: Option<u64>,
    pub open_prs: Option<u64>,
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
    MergedPulls {
        mode: crate::github::PrMode,
        items: Vec<crate::github::AccountPull>,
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
    UserActivity {
        page: crate::github::Page<crate::github::UserEvent>,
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
    if key.starts_with("dashboard:weather:") {
        return WEATHER_TTL_MS;
    }
    if key.starts_with("dashboard:pollen:") {
        return POLLEN_TTL_MS;
    }
    if key.starts_with("tempo:accountId:") {
        // Matches Electron's `tempo:accountId` policy: persists indefinitely
        // until explicitly invalidated on auth failure or connection removal.
        return i64::MAX / 4;
    }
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

/// Deterministic, length-framed scope digest isolating cached Tempo lookups to
/// one `(jira_origin, jira_email)` connection.
pub fn tempo_connection_scope(jira_origin: &str, jira_email: &str) -> String {
    use sha2::{Digest as _, Sha256};
    let origin = jira_origin.trim().to_ascii_lowercase();
    let email = jira_email.trim().to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update((origin.len() as u64).to_be_bytes());
    hasher.update(origin.as_bytes());
    hasher.update((email.len() as u64).to_be_bytes());
    hasher.update(email.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub fn tempo_account_cache_key(scope: &str) -> String {
    format!("tempo:accountId:{scope}")
}

pub fn tempo_issue_cache_key(scope: &str, issue_id: u64) -> String {
    format!("tempo:issue:{scope}:{issue_id}")
}

pub fn tempo_capex_cache_key(scope: &str, issue_key: &str) -> String {
    format!("tempo:capex:{scope}:{issue_key}")
}

/// Keyed SHA-256 coordinate bucket digest (~1 km resolution, matching
/// Electron's `COORD_TOLERANCE = 0.01`). Keying with an OS-keychain secret
/// prevents offline dictionary matching of persisted cache keys back to a city.
fn weather_coord_digest(secret: &[u8; 32], domain: &[u8], latitude: f64, longitude: f64) -> String {
    use sha2::{Digest as _, Sha256};
    let lat_bucket = (latitude * 100.0).round() as i64;
    let lon_bucket = (longitude * 100.0).round() as i64;
    let mut hasher = Sha256::new();
    hasher.update(secret);
    hasher.update((domain.len() as u64).to_be_bytes());
    hasher.update(domain);
    hasher.update(lat_bucket.to_be_bytes());
    hasher.update(lon_bucket.to_be_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(32);
    for byte in &digest[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

pub fn weather_cache_key(secret: &[u8; 32], latitude: f64, longitude: f64) -> String {
    format!(
        "dashboard:weather:{}",
        weather_coord_digest(secret, b"weather", latitude, longitude)
    )
}

pub fn pollen_cache_key(secret: &[u8; 32], latitude: f64, longitude: f64) -> String {
    format!(
        "dashboard:pollen:{}",
        weather_coord_digest(secret, b"pollen", latitude, longitude)
    )
}

fn serialized_len(data: &Value) -> Option<usize> {
    serde_json::to_string(data).ok().map(|s| s.len())
}

/// Build a bounded cache key for merged multi-account PR lists.
///
/// Uses the readable `pr:all:<account1>+<account2>:<mode>:d<days>` format when
/// it fits within [`MAX_KEY_LEN`], and falls back to a deterministic SHA-256
/// digest (`pr:all-h:<hex>:<mode>:d<days>`) when long scope combinations would
/// otherwise exceed the key ceiling.
pub fn merged_pulls_cache_key(account_keys: &[String], mode_key: &str, merged_days: u32) -> String {
    let fingerprint = account_keys.join("+");
    let readable = format!("pr:all:{fingerprint}:{mode_key}:d{merged_days}");
    if readable.len() <= MAX_KEY_LEN {
        return readable;
    }
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    for key in account_keys {
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key.as_bytes());
    }
    let hex = crate::sha256::hex(&hasher.finalize());
    format!("pr:all-h:{hex}:{mode_key}:d{merged_days}")
}

/// Build a bounded, account-set-scoped cache key for seen PR URL snapshots
/// (`seen-prs:<mode>:all-h:<sha256>`).
///
/// Sorts and deduplicates `account_keys` with length framing and excludes
/// `recently_merged_days` so seen-PR state stays bound to the configured
/// account set without leaking across configurations or exceeding [`MAX_KEY_LEN`].
pub fn seen_prs_cache_key(account_keys: &[String], mode_key: &str) -> String {
    let mut normalized: Vec<String> = account_keys
        .iter()
        .map(|key| key.to_ascii_lowercase())
        .collect();
    normalized.sort();
    normalized.dedup();
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    for key in &normalized {
        hasher.update((key.len() as u64).to_be_bytes());
        hasher.update(key.as_bytes());
    }
    let hex = crate::sha256::hex(&hasher.finalize());
    format!("seen-prs:{mode_key}:all-h:{hex}")
}

/// Persisted repository open issue/PR counts cache key (`repo-counts:<account>:<owner>/<repo>`).
pub fn repo_counts_cache_key(account_key: &str, repo_full_name: &str) -> String {
    format!(
        "repo-counts:{}:{}",
        account_key.to_ascii_lowercase(),
        repo_full_name.to_ascii_lowercase()
    )
}

/// Persisted user activity cache key (`user-activity:<account>:<login>`).
pub fn user_activity_cache_key(account_key: &str, login: &str) -> String {
    format!(
        "user-activity:{}:{}",
        account_key.to_ascii_lowercase(),
        login.to_ascii_lowercase()
    )
}

fn scope_matches_login(scope: &str, login_lower: &str) -> bool {
    scope
        .rsplit_once('/')
        .is_some_and(|(_, user)| user.eq_ignore_ascii_case(login_lower))
}

fn matches_login_invalidation(key: &str, login_lower: &str) -> bool {
    if key.starts_with("pr:all-h:")
        || key.starts_with("seen-prs:")
        || key.starts_with("dashboard:active-prs:")
    {
        return true;
    }
    for prefix in ["org-repos:", "org-overview:", "org-members:", "org-teams:"] {
        if let Some(scope) = key.strip_prefix(prefix) {
            return scope_matches_login(scope, login_lower);
        }
    }
    for prefix in ["repo-counts:", "user-activity:"] {
        if let Some(rest) = key.strip_prefix(prefix) {
            return rest
                .split(':')
                .next()
                .is_some_and(|scope| scope_matches_login(scope, login_lower));
        }
    }
    if let Some(rest) = key.strip_prefix("pr:all:") {
        return rest.split(':').next().is_some_and(|scopes| {
            scopes
                .split('+')
                .any(|s| scope_matches_login(s, login_lower))
        });
    }
    if let Some(rest) = key.strip_prefix("pr:") {
        return rest
            .split(':')
            .next()
            .is_some_and(|scope| scope_matches_login(scope, login_lower));
    }
    false
}

fn matches_account_invalidation(
    key: &str,
    account_key: &str,
    exact_keys: &[String],
    prefixes: &[String],
) -> bool {
    if exact_keys.iter().any(|exact| exact == key)
        || prefixes.iter().any(|prefix| key.starts_with(prefix))
    {
        return true;
    }
    key.strip_prefix("pr:all:")
        .and_then(|rest| rest.split(':').next())
        .is_some_and(|accounts| accounts.split('+').any(|item| item == account_key))
}

fn normalize_entry(
    key: &str,
    entry: StoredEntry,
    now_ms: Option<i64>,
    byte_limit: usize,
) -> Option<StoredEntry> {
    if key.is_empty() || key.len() > MAX_KEY_LEN || key.chars().any(char::is_control) {
        return None;
    }
    if entry.schema_version != SCHEMA_VERSION {
        return None;
    }
    let last_accessed_at = if let Some(now_ms) = now_ms {
        let age = now_ms.checked_sub(entry.fetched_at)?;
        if !(0..ttl_ms(key)).contains(&age) {
            return None;
        }
        if entry.last_accessed_at >= entry.fetched_at && entry.last_accessed_at <= now_ms {
            entry.last_accessed_at
        } else {
            entry.fetched_at
        }
    } else if entry.last_accessed_at >= entry.fetched_at {
        entry.last_accessed_at
    } else {
        entry.fetched_at
    };
    let bytes = serialized_len(&entry.data)?;
    if bytes > byte_limit {
        return None;
    }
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
    now_ms: Option<i64>,
    entry_limit: usize,
    byte_limit: usize,
) -> (BTreeMap<String, StoredEntry>, bool) {
    let original_len = raw.len();
    let mut changed = false;
    let mut entries = BTreeMap::new();
    for (key, entry) in raw {
        let orig_bytes = entry.serialized_bytes;
        let orig_accessed = entry.last_accessed_at;
        if let Some(normalized) = normalize_entry(&key, entry, now_ms, byte_limit) {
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

const REMOVE_LOCK_TIMEOUT: Duration = Duration::from_secs(2);

fn acquire_cross_process_lock(
    path: &Path,
) -> Result<Option<std::fs::File>, cache_file::WriteError> {
    acquire_cross_process_lock_for(path, None)
}

fn acquire_cross_process_lock_for(
    path: &Path,
    timeout: Option<Duration>,
) -> Result<Option<std::fs::File>, cache_file::WriteError> {
    let lock_path = path.with_file_name(LOCK_FILE_NAME);
    if let Some(parent) = lock_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|source| ConfigError::Write {
            path: lock_path.clone(),
            source,
        })?;
    }
    if !cache_file::may_replace(&lock_path).map_err(|source| ConfigError::Write {
        path: lock_path.clone(),
        source,
    })? {
        return Err(cache_file::WriteError::NotRegular);
    }
    let mut options = OpenOptions::new();
    options.create(true).read(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(&lock_path)
        .map_err(|source| ConfigError::Write {
            path: lock_path.clone(),
            source,
        })?;
    let locked = match timeout {
        Some(dur) => file_lock::acquire_for(&file, dur),
        None => file_lock::acquire(&file),
    }
    .map_err(|source| ConfigError::Write {
        path: lock_path.clone(),
        source,
    })?;
    Ok(locked.then_some(file))
}

fn combine_generation(local_gen: u64, disk_epoch: u64) -> u64 {
    ((disk_epoch & 0xFFFF_FFFF) << 32) | (local_gen & 0xFFFF_FFFF)
}

#[derive(Debug, Clone, Copy, Default)]
struct EpochMeta {
    clear_epoch: u64,
    high_water_ms: i64,
}

fn read_epoch_meta(path: &Path) -> Result<EpochMeta, cache_file::WriteError> {
    let epoch_path = path.with_file_name(EPOCH_FILE_NAME);
    match std::fs::symlink_metadata(&epoch_path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(EpochMeta::default()),
        Err(source) => {
            return Err(ConfigError::Write {
                path: epoch_path,
                source,
            }
            .into());
        }
        Ok(meta) if !meta.file_type().is_file() => {
            return Err(cache_file::WriteError::NotRegular);
        }
        Ok(_) => {}
    }
    let Some(bytes) = cache_file::read_bounded(&epoch_path, 128) else {
        return Ok(EpochMeta::default());
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return Ok(EpochMeta::default());
    };
    let mut parts = text.split_whitespace();
    let clear_epoch = parts
        .next()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    let high_water_ms = parts
        .next()
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(0);
    Ok(EpochMeta {
        clear_epoch,
        high_water_ms,
    })
}

fn write_epoch_meta(path: &Path, meta: EpochMeta) -> Result<(), cache_file::WriteError> {
    let epoch_path = path.with_file_name(EPOCH_FILE_NAME);
    let body = format!("{} {}", meta.clear_epoch, meta.high_water_ms);
    cache_file::write_atomic(&epoch_path, EPOCH_STAGING_PREFIX, body.as_bytes())
}

fn read_raw_disk_entries(path: &Path) -> BTreeMap<String, StoredEntry> {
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
    envelope.entries
}

fn read_disk_entries(
    path: &Path,
    now_ms: i64,
    entry_limit: usize,
    byte_limit: usize,
) -> (BTreeMap<String, StoredEntry>, bool) {
    normalize_and_prune(
        read_raw_disk_entries(path),
        Some(now_ms),
        entry_limit,
        byte_limit,
    )
}

enum InvalidationTarget {
    Account {
        account_key: String,
        exact_keys: Vec<String>,
        prefixes: Vec<String>,
    },
    Login {
        login_lower: String,
    },
}

impl InvalidationTarget {
    fn matches(&self, key: &str) -> bool {
        match self {
            Self::Account {
                account_key,
                exact_keys,
                prefixes,
            } => matches_account_invalidation(key, account_key, exact_keys, prefixes),
            Self::Login { login_lower } => matches_login_invalidation(key, login_lower),
        }
    }
}

enum DiskMutation {
    Upsert {
        key: String,
        entry: StoredEntry,
        now_ms: i64,
        entry_limit: usize,
        byte_limit: usize,
        expected_disk_epoch: u64,
        access_times: BTreeMap<String, i64>,
    },
    Remove {
        target: InvalidationTarget,
    },
    Prune {
        now_ms: i64,
        entry_limit: usize,
        byte_limit: usize,
        expected_disk_epoch: u64,
    },
}

#[derive(Default)]
struct WriterOrder {
    /// Highest ticket of any full `clear`; supersedes all earlier mutations
    /// including account removals because the entire file was deleted.
    clear_floor_ticket: u64,
    /// Highest ticket of any `clear` or account `Remove`; supersedes earlier
    /// `Upsert` and `Prune` mutations without ever dropping another `Remove`.
    upsert_floor_ticket: u64,
    /// Highest applied upsert ticket per key so older writes for the same key
    /// cannot overwrite newer ones while distinct keys can commit in any order.
    key_tickets: BTreeMap<String, u64>,
    /// Monotonic high-water timestamp across writes committed by this writer so
    /// an older staged write committing out of order never drops a newer entry.
    max_write_now_ms: i64,
    /// Last disk `clear_epoch` observed or written by this process under the
    /// cross-process lock; seeing a higher epoch on disk before a local write
    /// proves another process modified the cache epoch.
    last_known_disk_epoch: u64,
}

/// Ticket-ordered disk writer so slow earlier saves can never replace a newer
/// snapshot or resurrect a cleared cache, including across Buddy processes.
struct DiskWriter {
    issued: AtomicU64,
    pending: AtomicUsize,
    last_local_epoch: AtomicU64,
    foreign_epoch_seen: AtomicU64,
    order: Mutex<WriterOrder>,
}

impl DiskWriter {
    fn new(initial_now_ms: i64, initial_disk_epoch: u64) -> Self {
        Self {
            issued: AtomicU64::new(0),
            pending: AtomicUsize::new(0),
            last_local_epoch: AtomicU64::new(initial_disk_epoch),
            foreign_epoch_seen: AtomicU64::new(0),
            order: Mutex::new(WriterOrder {
                clear_floor_ticket: 0,
                upsert_floor_ticket: 0,
                key_tickets: BTreeMap::new(),
                max_write_now_ms: initial_now_ms,
                last_known_disk_epoch: initial_disk_epoch,
            }),
        }
    }

    fn ticket(&self) -> u64 {
        self.issued.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn has_pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }

    fn apply_mutation(
        &self,
        ticket: u64,
        path: &Path,
        mutation: DiskMutation,
    ) -> Result<(), cache_file::WriteError> {
        let mut order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        match &mutation {
            DiskMutation::Upsert { key, .. } => {
                if ticket < order.upsert_floor_ticket
                    || order
                        .key_tickets
                        .get(key)
                        .is_some_and(|applied| ticket <= *applied)
                {
                    return Ok(());
                }
            }
            DiskMutation::Prune { .. } => {
                if ticket < order.upsert_floor_ticket {
                    return Ok(());
                }
            }
            DiskMutation::Remove { .. } => {
                // Only a full clear supersedes an earlier account removal; two
                // distinct account removals committing out of order must both run.
                if ticket < order.clear_floor_ticket {
                    return Ok(());
                }
                order.upsert_floor_ticket = order.upsert_floor_ticket.max(ticket);
                order.key_tickets.clear();
            }
        }
        let lock_timeout =
            matches!(mutation, DiskMutation::Remove { .. }).then_some(REMOVE_LOCK_TIMEOUT);
        let _lock = match acquire_cross_process_lock_for(path, lock_timeout)? {
            Some(file) => file,
            None => {
                return Err(ConfigError::Write {
                    path: path.to_path_buf(),
                    source: std::io::Error::other(
                        "native data cache lock is held by another process",
                    ),
                }
                .into());
            }
        };
        let (next, meta_before, meta_after) = match mutation {
            DiskMutation::Upsert {
                key,
                entry,
                now_ms,
                entry_limit,
                byte_limit,
                expected_disk_epoch,
                access_times,
            } => {
                // Drop stale saves staged before a clear or invalidation in another process.
                let meta = read_epoch_meta(path)?;
                if meta.clear_epoch != expected_disk_epoch {
                    if meta.clear_epoch > order.last_known_disk_epoch {
                        self.foreign_epoch_seen
                            .fetch_max(meta.clear_epoch, Ordering::AcqRel);
                        order.last_known_disk_epoch = meta.clear_epoch;
                    }
                    return Ok(());
                }
                let effective_now = order.max_write_now_ms.max(now_ms).max(meta.high_water_ms);
                order.max_write_now_ms = effective_now;
                // Read raw on-disk entries first under the shared high-water clock so
                // an older cross-process save never drops or overwrites a newer entry.
                let mut entries = read_raw_disk_entries(path);
                for (existing_key, disk_entry) in &mut entries {
                    if let Some(&mem_accessed) = access_times.get(existing_key)
                        && mem_accessed > disk_entry.last_accessed_at
                        && mem_accessed <= effective_now
                    {
                        disk_entry.last_accessed_at = mem_accessed;
                    }
                }
                if !entries
                    .get(&key)
                    .is_some_and(|existing| existing.fetched_at > entry.fetched_at)
                {
                    entries.insert(key.clone(), entry);
                }
                order.key_tickets.insert(key, ticket);
                let (pruned, _) =
                    normalize_and_prune(entries, Some(effective_now), entry_limit, byte_limit);
                // Persist an advancing high-water timestamp BEFORE writing the newer
                // entries so an interrupted write can never leave disk entries ahead
                // of the persisted high-water mark.
                let meta_before = (effective_now > meta.high_water_ms).then_some(EpochMeta {
                    clear_epoch: meta.clear_epoch,
                    high_water_ms: effective_now,
                });
                (Some(pruned), meta_before, None)
            }
            DiskMutation::Remove { target } => {
                // Persist stripped entries BEFORE bumping clear_epoch so another
                // process reloading on the new epoch always observes the removal.
                let meta = read_epoch_meta(path)?;
                if meta.clear_epoch > order.last_known_disk_epoch {
                    self.foreign_epoch_seen
                        .fetch_max(meta.clear_epoch, Ordering::AcqRel);
                }
                let next_meta = EpochMeta {
                    clear_epoch: meta.clear_epoch.wrapping_add(1),
                    high_water_ms: meta.high_water_ms,
                };
                let updated_entries = if std::fs::symlink_metadata(path).is_ok() {
                    let mut entries = read_raw_disk_entries(path);
                    let before = entries.len();
                    entries.retain(|key, _| !target.matches(key));
                    (entries.len() != before).then_some(entries)
                } else {
                    None
                };
                (updated_entries, None, Some(next_meta))
            }
            DiskMutation::Prune {
                now_ms,
                entry_limit,
                byte_limit,
                expected_disk_epoch,
            } => {
                if std::fs::symlink_metadata(path).is_err() {
                    return Ok(());
                }
                let meta = read_epoch_meta(path)?;
                if meta.clear_epoch != expected_disk_epoch {
                    if meta.clear_epoch > order.last_known_disk_epoch {
                        self.foreign_epoch_seen
                            .fetch_max(meta.clear_epoch, Ordering::AcqRel);
                        order.last_known_disk_epoch = meta.clear_epoch;
                    }
                    return Ok(());
                }
                let effective_now = order.max_write_now_ms.max(now_ms).max(meta.high_water_ms);
                order.max_write_now_ms = effective_now;
                let (entries, changed) =
                    read_disk_entries(path, effective_now, entry_limit, byte_limit);
                if !changed {
                    return Ok(());
                }
                (Some(entries), None, None)
            }
        };
        if let Some(meta) = meta_before {
            write_epoch_meta(path, meta)?;
        }
        if let Some(entries) = next {
            let body = serde_json::to_vec(&StoredEnvelope {
                version: SCHEMA_VERSION,
                entries,
            })
            .map_err(|source| ConfigError::Write {
                path: path.to_path_buf(),
                source: std::io::Error::other(source),
            })?;
            cache_file::write_atomic(path, STAGING_PREFIX, &body)?;
        }
        if let Some(meta) = meta_after {
            write_epoch_meta(path, meta)?;
            order.last_known_disk_epoch = order.last_known_disk_epoch.max(meta.clear_epoch);
            self.last_local_epoch
                .fetch_max(meta.clear_epoch, Ordering::AcqRel);
        }
        Ok(())
    }

    fn clear_with_ticket(&self, ticket: u64, path: &Path) -> std::io::Result<u64> {
        let mut order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        if ticket < order.clear_floor_ticket {
            return Ok(read_epoch_meta(path)
                .map(|meta| meta.clear_epoch)
                .unwrap_or(0));
        }
        order.upsert_floor_ticket = order.upsert_floor_ticket.max(ticket);
        order.key_tickets.clear();
        let _lock = match acquire_cross_process_lock(path) {
            Ok(Some(file)) => Some(file),
            Ok(None) => {
                return Err(std::io::Error::other(
                    "native data cache lock is held by another process",
                ));
            }
            Err(cache_file::WriteError::NotRegular) => {
                return Err(std::io::Error::other(
                    "the cache lock path is not a regular file",
                ));
            }
            Err(cache_file::WriteError::Write(err)) => {
                return Err(std::io::Error::other(err.to_string()));
            }
        };
        cache_file::remove_regular(path)?;
        // Advance clear_floor_ticket only after deletion succeeds so a failed
        // clear never suppresses earlier account removals.
        order.clear_floor_ticket = ticket;
        let meta = read_epoch_meta(path).map_err(|err| std::io::Error::other(err.to_string()))?;
        let next = meta.clear_epoch.wrapping_add(1);
        write_epoch_meta(
            path,
            EpochMeta {
                clear_epoch: next,
                high_water_ms: meta.high_water_ms,
            },
        )
        .map_err(|err| std::io::Error::other(err.to_string()))?;
        order.last_known_disk_epoch = order.last_known_disk_epoch.max(next);
        self.last_local_epoch.fetch_max(next, Ordering::AcqRel);
        Ok(next)
    }
}

/// A staged, ticket-ordered disk write that can be committed off the UI thread.
pub struct DiskWrite {
    writer: Arc<DiskWriter>,
    ticket: u64,
    path: PathBuf,
    mutation: Option<DiskMutation>,
}

impl DiskWrite {
    /// Execute the write unless a newer save or clear has already run.
    pub fn commit(mut self) -> Result<(), cache_file::WriteError> {
        let Some(mutation) = self.mutation.take() else {
            return Ok(());
        };
        self.writer
            .apply_mutation(self.ticket, &self.path, mutation)
    }
}

impl Drop for DiskWrite {
    fn drop(&mut self) {
        self.writer.pending.fetch_sub(1, Ordering::SeqCst);
    }
}

struct CacheState {
    entries: BTreeMap<String, StoredEntry>,
    clear_generation: u64,
    full_clear_generation: u64,
    account_generations: BTreeMap<String, u64>,
    login_generations: BTreeMap<String, u64>,
    seen_disk_epoch: u64,
    seen_foreign_epoch: u64,
    entry_limit: usize,
    byte_limit: usize,
}

/// Process-wide disk-backed data cache.
pub struct DataCache {
    path: Option<PathBuf>,
    state: Mutex<CacheState>,
    writer: Arc<DiskWriter>,
}

/// Outcome of an account-scoped [`DataCache::put_for_account`] write.
pub enum PutOutcome {
    /// Entry was accepted into memory (with an optional staged [`DiskWrite`]
    /// when the cache is disk-backed).
    Stored(Option<Box<DiskWrite>>),
    /// Entry was rejected because the account or cache generation advanced,
    /// or the key/payload failed validation.
    Rejected,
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
        let seen_disk_epoch = path
            .as_deref()
            .and_then(|path| read_epoch_meta(path).ok())
            .map(|meta| meta.clear_epoch)
            .unwrap_or(0);
        let writer = Arc::new(DiskWriter::new(now_ms, seen_disk_epoch));
        let entries = match &path {
            Some(path) => Self::load_from_disk(
                path,
                now_ms,
                entry_limit,
                byte_limit,
                seen_disk_epoch,
                &writer,
            ),
            None => BTreeMap::new(),
        };
        Self {
            path,
            state: Mutex::new(CacheState {
                entries,
                clear_generation: 0,
                full_clear_generation: 0,
                account_generations: BTreeMap::new(),
                login_generations: BTreeMap::new(),
                seen_disk_epoch,
                seen_foreign_epoch: 0,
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
        expected_disk_epoch: u64,
        writer: &DiskWriter,
    ) -> BTreeMap<String, StoredEntry> {
        let (entries, changed) = read_disk_entries(path, now_ms, entry_limit, byte_limit);
        if changed {
            let ticket = writer.ticket();
            if let Err(err) = writer.apply_mutation(
                ticket,
                path,
                DiskMutation::Prune {
                    now_ms,
                    entry_limit,
                    byte_limit,
                    expected_disk_epoch,
                },
            ) {
                log::warn!("native data cache pruning could not be persisted: {err}");
            }
        }
        entries
    }

    fn sync_disk_epoch(&self, state: &mut CacheState, now_ms: Option<i64>) -> u64 {
        let Some(path) = self.path.as_deref() else {
            return 0;
        };
        let disk_epoch = read_epoch_meta(path)
            .map(|meta| meta.clear_epoch)
            .unwrap_or(0);
        let foreign_epoch = self.writer.foreign_epoch_seen.load(Ordering::Acquire);
        let disk_changed = disk_epoch != state.seen_disk_epoch;
        let foreign_detected = foreign_epoch > state.seen_foreign_epoch;
        if disk_changed || foreign_detected {
            // Reload and validate from disk so another process's Clear drops
            // everything, account invalidation drops only the revoked account,
            // and tampered schema versions or oversized payloads are rejected.
            if disk_changed {
                let (validated, _) = normalize_and_prune(
                    read_raw_disk_entries(path),
                    now_ms,
                    state.entry_limit,
                    state.byte_limit,
                );
                state.entries = validated;
            }
            if foreign_detected || disk_epoch > self.writer.last_local_epoch.load(Ordering::Acquire)
            {
                state.full_clear_generation = state.full_clear_generation.wrapping_add(1);
            }
            state.seen_foreign_epoch = state.seen_foreign_epoch.max(foreign_epoch);
            state.seen_disk_epoch = disk_epoch;
        }
        disk_epoch
    }

    /// Whether this cache is backed by a file on disk (`false` for memory-only
    /// caches such as fixture runs without `BUDDY_CACHE_DIR`).
    pub fn is_persistent(&self) -> bool {
        self.path.is_some()
    }

    /// Current cross-process disk epoch observed from `.native-data-cache.epoch`
    /// (`0` for memory-only caches).
    pub fn disk_epoch(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.sync_disk_epoch(&mut state, None)
    }

    /// Monotonic generation bumped on local [`clear`](Self::clear) or any
    /// cross-process disk epoch advance (such as revocation or clear in another
    /// Buddy process). Ordinary local account write invalidations do not bump
    /// this counter.
    pub fn full_clear_generation(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.sync_disk_epoch(&mut state, None);
        state.full_clear_generation
    }

    fn account_generation_locked(
        state: &CacheState,
        account_key: &str,
        username: &str,
    ) -> (u64, u64, u64) {
        let acct_gen = state
            .account_generations
            .get(account_key)
            .copied()
            .unwrap_or(0);
        let login_gen = state
            .login_generations
            .get(&username.to_ascii_lowercase())
            .copied()
            .unwrap_or(0);
        (state.full_clear_generation, acct_gen, login_gen)
    }

    /// Account-scoped invalidation tuple combining full clears (including
    /// cross-process clears/evictions), per-account invalidations, and
    /// per-login invalidations. Revoking or writing a different account does
    /// not advance this tuple for an unaffected account.
    pub fn account_generation(&self, account_key: &str, username: &str) -> (u64, u64, u64) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.sync_disk_epoch(&mut state, None);
        Self::account_generation_locked(&state, account_key, username)
    }

    /// Monotonic generation bumped on every [`clear`](Self::clear) or
    /// [`invalidate_account`](Self::invalidate_account) and combined with the
    /// cross-process clear epoch on disk. Callers capture this before starting
    /// async fetches so pre-clear responses cannot repopulate the cache.
    pub fn clear_generation(&self) -> u64 {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let disk_epoch = self.sync_disk_epoch(&mut state, None);
        combine_generation(state.clear_generation, disk_epoch)
    }

    /// Read a fresh, validated entry for `key` and update its access time.
    pub fn get<T: DeserializeOwned>(&self, key: &str, now_ms: i64) -> Option<CachedValue<T>> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.sync_disk_epoch(&mut state, Some(now_ms));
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
        let disk_epoch = self.sync_disk_epoch(&mut state, Some(now_ms));
        if combine_generation(state.clear_generation, disk_epoch) != expected_generation
            || bytes > state.byte_limit
        {
            return None;
        }
        let entry = StoredEntry {
            data,
            fetched_at: now_ms,
            schema_version: SCHEMA_VERSION,
            last_accessed_at: now_ms,
            serialized_bytes: bytes,
        };
        state.entries.insert(key.clone(), entry);
        let entry_limit = state.entry_limit;
        let byte_limit = state.byte_limit;
        let taken = std::mem::take(&mut state.entries);
        let (pruned, _) = normalize_and_prune(taken, Some(now_ms), entry_limit, byte_limit);
        state.entries = pruned;
        let entry = state.entries.get(&key).cloned()?;
        let access_times: BTreeMap<String, i64> = state
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.last_accessed_at))
            .collect();
        // Stage and acquire the disk ticket while still holding `state` so no
        // concurrent invalidation or clear can interleave between generation
        // validation and ticket issuance.
        self.stage_mutation(DiskMutation::Upsert {
            key,
            entry,
            now_ms,
            entry_limit,
            byte_limit,
            expected_disk_epoch: disk_epoch,
            access_times,
        })
    }

    /// Atomically verify `expected_account_gen` (under the state lock after
    /// syncing cross-process disk epoch) and store `value` under `key`.
    pub fn put_for_account<T: Serialize>(
        &self,
        account_key: &str,
        username: &str,
        expected_account_gen: (u64, u64, u64),
        key: impl Into<String>,
        value: &T,
        now_ms: i64,
    ) -> PutOutcome {
        let key = key.into();
        if key.is_empty() || key.len() > 512 || key.chars().any(char::is_control) {
            return PutOutcome::Rejected;
        }
        let Ok(data) = serde_json::to_value(value) else {
            return PutOutcome::Rejected;
        };
        let Some(bytes) = serialized_len(&data) else {
            return PutOutcome::Rejected;
        };
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let disk_epoch = self.sync_disk_epoch(&mut state, Some(now_ms));
        if Self::account_generation_locked(&state, account_key, username) != expected_account_gen
            || bytes > state.byte_limit
        {
            return PutOutcome::Rejected;
        }
        let entry = StoredEntry {
            data,
            fetched_at: now_ms,
            schema_version: SCHEMA_VERSION,
            last_accessed_at: now_ms,
            serialized_bytes: bytes,
        };
        state.entries.insert(key.clone(), entry);
        let entry_limit = state.entry_limit;
        let byte_limit = state.byte_limit;
        let taken = std::mem::take(&mut state.entries);
        let (pruned, _) = normalize_and_prune(taken, Some(now_ms), entry_limit, byte_limit);
        state.entries = pruned;
        let Some(entry) = state.entries.get(&key).cloned() else {
            return PutOutcome::Rejected;
        };
        let access_times: BTreeMap<String, i64> = state
            .entries
            .iter()
            .map(|(k, v)| (k.clone(), v.last_accessed_at))
            .collect();
        PutOutcome::Stored(
            self.stage_mutation(DiskMutation::Upsert {
                key,
                entry,
                now_ms,
                entry_limit,
                byte_limit,
                expected_disk_epoch: disk_epoch,
                access_times,
            })
            .map(Box::new),
        )
    }

    fn account_invalidation_targets(
        account_key: &str,
        include_seen: bool,
    ) -> (Vec<String>, Vec<String>) {
        let exact_keys = vec![
            format!("org-repos:{account_key}"),
            format!("org-overview:{account_key}"),
            format!("org-members:{account_key}"),
            format!("org-teams:{account_key}"),
        ];
        let mut prefixes = vec![
            format!("pr:{account_key}:"),
            format!("repo-counts:{account_key}:"),
            format!("user-activity:{account_key}:"),
            "pr:all-h:".to_string(),
            "dashboard:active-prs:".to_string(),
        ];
        if include_seen {
            prefixes.push("seen-prs:".to_string());
        }
        (exact_keys, prefixes)
    }

    fn invalidate_account_inner(&self, account_key: &str, include_seen: bool) -> Option<DiskWrite> {
        let (exact_keys, prefixes) = Self::account_invalidation_targets(account_key, include_seen);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.clear_generation = state.clear_generation.wrapping_add(1);
        let acct_entry = state
            .account_generations
            .entry(account_key.to_string())
            .or_insert(0);
        *acct_entry = acct_entry.wrapping_add(1);
        state.entries.retain(|key, _| {
            !matches_account_invalidation(key, account_key, &exact_keys, &prefixes)
        });
        // Acquire the disk ticket while holding `state` so its ticket is
        // strictly ordered with respect to any concurrent `put`.
        self.stage_mutation(DiskMutation::Remove {
            target: InvalidationTarget::Account {
                account_key: account_key.to_string(),
                exact_keys,
                prefixes,
            },
        })
    }

    /// Remove every cached GitHub/dashboard entry tied to `account_key` (including
    /// `seen-prs:` snapshots), bump [`clear_generation`](Self::clear_generation)
    /// so in-flight reads cannot repopulate stale rows, and return a staged
    /// [`DiskWrite`]. Use for account removal or access revocation.
    pub fn invalidate_account(&self, account_key: &str) -> Option<DiskWrite> {
        self.invalidate_account_inner(account_key, true)
    }

    /// Remove cached GitHub data entries tied to `account_key` after an ordinary
    /// write while preserving persisted `seen-prs:` unread tracking across restarts.
    pub fn invalidate_account_data(&self, account_key: &str) -> Option<DiskWrite> {
        self.invalidate_account_inner(account_key, false)
    }

    /// Remove every cached GitHub/dashboard entry tied to any organization
    /// using `username` (both in memory and on disk, including disk-only
    /// sibling organizations never queried in this process).
    pub fn invalidate_login(&self, username: &str) -> Option<DiskWrite> {
        let login_lower = username.to_ascii_lowercase();
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.clear_generation = state.clear_generation.wrapping_add(1);
        let login_entry = state
            .login_generations
            .entry(login_lower.clone())
            .or_insert(0);
        *login_entry = login_entry.wrapping_add(1);
        state
            .entries
            .retain(|key, _| !matches_login_invalidation(key, &login_lower));
        self.stage_mutation(DiskMutation::Remove {
            target: InvalidationTarget::Login { login_lower },
        })
    }

    /// Remove every cached GitHub/dashboard entry tied to `username` across all
    /// organizations and persist the removal synchronously.
    pub fn invalidate_login_sync(&self, username: &str) {
        if let Some(write) = self.invalidate_login(username) {
            let _ = write.commit();
        }
    }

    /// Remove every cached GitHub/dashboard entry tied to `account_key` (including
    /// `seen-prs:` snapshots) and persist synchronously (used on access revocation).
    pub fn invalidate_account_sync(&self, account_key: &str) {
        if let Some(write) = self.invalidate_account(account_key)
            && let Err(err) = write.commit()
        {
            log::warn!("native data cache invalidation could not be persisted: {err}");
        }
    }

    /// Remove cached GitHub data entries tied to `account_key` and persist
    /// synchronously after ordinary GitHub writes, preserving `seen-prs:` state.
    pub fn invalidate_account_data_sync(&self, account_key: &str) {
        if let Some(write) = self.invalidate_account_data(account_key)
            && let Err(err) = write.commit()
        {
            log::warn!("native data cache write invalidation could not be persisted: {err}");
        }
    }

    /// Remove every persisted Tempo entry (`tempo:accountId`, `tempo:issue`,
    /// `tempo:capex`) scoped to one Jira connection and persist synchronously.
    pub fn invalidate_tempo_scope_sync(&self, scope: &str) {
        let exact_keys = vec![tempo_account_cache_key(scope)];
        let prefixes = vec![
            format!("tempo:issue:{scope}:"),
            format!("tempo:capex:{scope}:"),
        ];
        let write = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.clear_generation = state.clear_generation.wrapping_add(1);
            state.entries.retain(|key, _| {
                !exact_keys.iter().any(|exact| exact == key)
                    && !prefixes.iter().any(|prefix| key.starts_with(prefix))
            });
            self.stage_mutation(DiskMutation::Remove {
                target: InvalidationTarget::Account {
                    account_key: format!("tempo:{scope}"),
                    exact_keys,
                    prefixes,
                },
            })
        };
        if let Some(write) = write
            && let Err(err) = write.commit()
        {
            log::warn!("native data cache Tempo invalidation could not be persisted: {err}");
        }
    }

    /// Remove every persisted Tempo entry across all scopes and persist synchronously.
    pub fn invalidate_all_tempo_sync(&self) {
        let prefixes = vec!["tempo:".to_owned()];
        let write = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.clear_generation = state.clear_generation.wrapping_add(1);
            state
                .entries
                .retain(|key, _| !prefixes.iter().any(|prefix| key.starts_with(prefix)));
            self.stage_mutation(DiskMutation::Remove {
                target: InvalidationTarget::Account {
                    account_key: "tempo:*".to_owned(),
                    exact_keys: Vec::new(),
                    prefixes,
                },
            })
        };
        if let Some(write) = write
            && let Err(err) = write.commit()
        {
            log::warn!("native data cache Tempo invalidation could not be persisted: {err}");
        }
    }

    /// Drop all in-memory entries, bump [`clear_generation`](Self::clear_generation),
    /// supersede any pending disk writes, and delete `native-data-cache.json`.
    pub fn clear(&self) -> Result<(), String> {
        let ticket = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            state.clear_generation = state.clear_generation.wrapping_add(1);
            state.full_clear_generation = state.full_clear_generation.wrapping_add(1);
            state.entries.clear();
            self.writer.ticket()
        };
        match &self.path {
            Some(path) => {
                let new_epoch = self.writer.clear_with_ticket(ticket, path).map_err(|err| {
                    log::warn!("native data cache was not cleared: {err}");
                    format!("The saved native data cache could not be deleted ({err}).")
                })?;
                let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
                if new_epoch > state.seen_disk_epoch {
                    state.seen_disk_epoch = new_epoch;
                }
                Ok(())
            }
            None => Ok(()),
        }
    }

    /// Validated storage stats across `native-data-cache.json` and, when
    /// provided and not suppressed by a failed clear, `finance-quotes.json`
    /// (counted as one snapshot).
    pub fn stats(&self, finance_path: Option<&Path>, now_ms: i64) -> StorageStats {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.sync_disk_epoch(&mut state, Some(now_ms));
        let entry_limit = state.entry_limit;
        let byte_limit = state.byte_limit;
        // If another process cleared the file on disk while we have no pending
        // local write, drop our stale in-memory copy so the readout matches disk.
        if let Some(path) = &self.path
            && !self.writer.has_pending()
            && std::fs::symlink_metadata(path).is_err()
        {
            state.entries.clear();
        }
        let taken = std::mem::take(&mut state.entries);
        let (pruned, _) = normalize_and_prune(taken, Some(now_ms), entry_limit, byte_limit);
        state.entries = pruned;
        let mut entry_count = state.entries.len();
        let mut total_bytes: u64 = state
            .entries
            .values()
            .map(|entry| entry.serialized_bytes as u64)
            .sum();
        drop(state);

        if let Some(finance_path) = finance_path
            && !finance::cache::Writer::shared(finance_path).stats_suppressed()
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

    fn stage_mutation(&self, mutation: DiskMutation) -> Option<DiskWrite> {
        let path = self.path.clone()?;
        let ticket = self.writer.ticket();
        self.writer.pending.fetch_add(1, Ordering::SeqCst);
        Some(DiskWrite {
            writer: self.writer.clone(),
            ticket,
            path,
            mutation: Some(mutation),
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
    fn invalidate_account_is_delimiter_aware_and_blocks_inflight_pre_write_reads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();
        for (key, value) in [
            ("pr:org/alice:my-prs:d7", json!(1)),
            ("org-repos:org/alice", json!(2)),
            ("org-overview:org/alice", json!(3)),
            ("org-members:org/alice", json!(4)),
            ("org-teams:org/alice", json!(5)),
            ("pr:org/alice-work:my-prs:d7", json!(6)),
            ("org-repos:org/alice-work", json!(7)),
            ("org-overview:org/alice-work", json!(8)),
            ("org-members:org/alice-work", json!(9)),
            ("org-teams:org/alice-work", json!(10)),
            ("pr:org/bob:my-prs:d7", json!(11)),
            ("dashboard:active-prs:fp", json!(12)),
        ] {
            cache
                .put(generation, key, &value, NOW)
                .unwrap()
                .commit()
                .unwrap();
        }

        cache.invalidate_account_sync("org/alice");
        assert!(cache.clear_generation() > generation);
        // An in-flight read started before the write cannot repopulate post-invalidation.
        assert!(
            cache
                .put(generation, "pr:org/alice:my-prs:d7", &json!(99), NOW + 5)
                .is_none()
        );

        let reopened = DataCache::open(Some(path), NOW + 10);
        for evicted in [
            "pr:org/alice:my-prs:d7",
            "org-repos:org/alice",
            "org-overview:org/alice",
            "org-members:org/alice",
            "org-teams:org/alice",
            "dashboard:active-prs:fp",
        ] {
            assert!(
                reopened.get::<Value>(evicted, NOW + 10).is_none(),
                "{evicted} should have been evicted"
            );
        }
        for preserved in [
            ("pr:org/alice-work:my-prs:d7", json!(6)),
            ("org-repos:org/alice-work", json!(7)),
            ("org-overview:org/alice-work", json!(8)),
            ("org-members:org/alice-work", json!(9)),
            ("org-teams:org/alice-work", json!(10)),
            ("pr:org/bob:my-prs:d7", json!(11)),
        ] {
            assert_eq!(
                reopened.get::<Value>(preserved.0, NOW + 10).unwrap().data,
                preserved.1,
                "{} must not be evicted by prefix match",
                preserved.0
            );
        }
    }

    #[test]
    fn cross_process_clear_is_not_resurrected_by_another_process_saving_one_entry() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache_a = DataCache::open(Some(path.clone()), NOW);
        let gen_a = cache_a.clear_generation();
        cache_a
            .put(gen_a, "pr:org/alice:my-prs:d7", &json!(1), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache_a
            .put(gen_a, "org-repos:org/alice", &json!(2), NOW)
            .unwrap()
            .commit()
            .unwrap();

        // A second Buddy process loads the same disk cache into memory and stages
        // an upsert BEFORE Process A clears the cache.
        let cache_b = DataCache::open(Some(path.clone()), NOW + 1);
        assert_eq!(cache_b.stats(None, NOW + 1).entry_count, 2);
        let pre_clear_gen_b = cache_b.clear_generation();
        let pending_pre_clear = cache_b
            .put(
                pre_clear_gen_b,
                "pr:org/alice:reviews:d7",
                &json!(99),
                NOW + 1,
            )
            .unwrap();

        // Process A clears cached data on disk.
        cache_a.clear().unwrap();
        assert!(!path.exists());
        assert_eq!(cache_b.stats(None, NOW + 2).entry_count, 0);
        assert!(
            cache_b
                .get::<Value>("pr:org/alice:my-prs:d7", NOW + 2)
                .is_none()
        );

        // Process B's staged pre-clear upsert must NOT recreate the cleared file.
        pending_pre_clear.commit().unwrap();
        assert!(!path.exists());
        // A fetch that started in Process B before A's clear is also rejected.
        assert!(
            cache_b
                .put(
                    pre_clear_gen_b,
                    "pr:org/alice:reviews:d7",
                    &json!(100),
                    NOW + 5,
                )
                .is_none()
        );

        // Process B later persists one fresh entry; it must not resurrect A's cleared entries.
        let gen_b = cache_b.clear_generation();
        cache_b
            .put(gen_b, "org-teams:org/bob", &json!(["core"]), NOW + 10)
            .unwrap()
            .commit()
            .unwrap();

        let reopened = DataCache::open(Some(path), NOW + 20);
        assert!(
            reopened
                .get::<Value>("pr:org/alice:my-prs:d7", NOW + 20)
                .is_none()
        );
        assert!(
            reopened
                .get::<Value>("org-repos:org/alice", NOW + 20)
                .is_none()
        );
        assert!(
            reopened
                .get::<Value>("pr:org/alice:reviews:d7", NOW + 20)
                .is_none()
        );
        assert_eq!(
            reopened
                .get::<Value>("org-teams:org/bob", NOW + 20)
                .unwrap()
                .data,
            json!(["core"])
        );
    }

    #[test]
    fn out_of_order_commits_keep_newer_distinct_keys_and_respect_recent_reads_on_eviction() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open_with_limits(Some(path.clone()), NOW, 2, BYTE_LIMIT);
        let generation = cache.clear_generation();

        // Stage an older write first and a newer write for a different key second,
        // then commit the newer write BEFORE the older one.
        let older = cache
            .put(generation, "org-members:org/a", &json!(["a"]), NOW + 10)
            .unwrap();
        let newer = cache
            .put(generation, "org-members:org/b", &json!(["b"]), NOW + 50)
            .unwrap();
        newer.commit().unwrap();
        older.commit().unwrap();

        let after_out_of_order =
            DataCache::open_with_limits(Some(path.clone()), NOW + 60, 2, BYTE_LIMIT);
        assert_eq!(
            after_out_of_order
                .get::<Value>("org-members:org/a", NOW + 60)
                .unwrap()
                .data,
            json!(["a"])
        );
        assert_eq!(
            after_out_of_order
                .get::<Value>("org-members:org/b", NOW + 60)
                .unwrap()
                .data,
            json!(["b"])
        );

        // Read `org/a` at NOW + 70 so it becomes more recently used than `org/b` (NOW + 50),
        // then insert a third same-priority entry pushing over the 2-entry budget.
        assert!(cache.get::<Value>("org-members:org/a", NOW + 70).is_some());
        cache
            .put(generation, "org-members:org/c", &json!(["c"]), NOW + 80)
            .unwrap()
            .commit()
            .unwrap();

        let reopened = DataCache::open_with_limits(Some(path), NOW + 90, 2, BYTE_LIMIT);
        assert!(
            reopened
                .get::<Value>("org-members:org/a", NOW + 90)
                .is_some(),
            "recently read entry must survive disk eviction"
        );
        assert!(
            reopened
                .get::<Value>("org-members:org/b", NOW + 90)
                .is_none(),
            "less recently used same-priority entry should be evicted"
        );
        assert!(
            reopened
                .get::<Value>("org-members:org/c", NOW + 90)
                .is_some()
        );
    }

    #[test]
    fn cross_process_invalidation_and_older_cross_process_saves_preserve_security_and_newer_values()
    {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache_a = DataCache::open(Some(path.clone()), NOW);
        let gen_a = cache_a.clear_generation();
        cache_a
            .put(gen_a, "org-repos:org/alice", &json!(["private"]), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache_a
            .put(gen_a, "org-repos:org/bob", &json!(["bob-repo"]), NOW)
            .unwrap()
            .commit()
            .unwrap();

        // Process B loads both accounts and stages a pre-invalidation upsert for alice.
        let cache_b = DataCache::open(Some(path.clone()), NOW + 1);
        let gen_b = cache_b.clear_generation();
        let staged_alice = cache_b
            .put(gen_b, "pr:org/alice:my-prs:d7", &json!(["stale"]), NOW + 2)
            .unwrap();

        // Process A invalidates alice; Process B must drop alice both in memory and on commit,
        // while keeping bob intact.
        cache_a.invalidate_account_sync("org/alice");
        assert!(
            cache_b
                .get::<Value>("org-repos:org/alice", NOW + 5)
                .is_none()
        );
        assert_eq!(
            cache_b
                .get::<Value>("org-repos:org/bob", NOW + 5)
                .unwrap()
                .data,
            json!(["bob-repo"])
        );
        staged_alice.commit().unwrap();
        let after_invalidation = DataCache::open(Some(path.clone()), NOW + 6);
        assert!(
            after_invalidation
                .get::<Value>("pr:org/alice:my-prs:d7", NOW + 6)
                .is_none()
        );
        assert_eq!(
            after_invalidation
                .get::<Value>("org-repos:org/bob", NOW + 6)
                .unwrap()
                .data,
            json!(["bob-repo"])
        );

        // Process A stages older saves at NOW + 10 while Process B commits newer saves at NOW + 50.
        let gen_a2 = cache_a.clear_generation();
        let gen_b2 = cache_b.clear_generation();
        let older_unrelated = cache_a
            .put(gen_a2, "org-members:org/a", &json!(["a"]), NOW + 10)
            .unwrap();
        let older_shared = cache_a
            .put(gen_a2, "org-teams:org/shared", &json!(["old"]), NOW + 10)
            .unwrap();

        cache_b
            .put(gen_b2, "org-members:org/b", &json!(["b"]), NOW + 50)
            .unwrap()
            .commit()
            .unwrap();
        cache_b
            .put(gen_b2, "org-teams:org/shared", &json!(["new"]), NOW + 50)
            .unwrap()
            .commit()
            .unwrap();

        older_unrelated.commit().unwrap();
        older_shared.commit().unwrap();

        let final_disk = DataCache::open(Some(path.clone()), NOW + 60);
        assert_eq!(
            final_disk
                .get::<Value>("org-members:org/a", NOW + 60)
                .unwrap()
                .data,
            json!(["a"])
        );
        assert_eq!(
            final_disk
                .get::<Value>("org-members:org/b", NOW + 60)
                .unwrap()
                .data,
            json!(["b"])
        );
        assert_eq!(
            final_disk
                .get::<Value>("org-teams:org/shared", NOW + 60)
                .unwrap()
                .data,
            json!(["new"])
        );

        // Two distinct account removals committing out of order must both apply on disk.
        let remove_a = final_disk.invalidate_account("org/a").unwrap();
        let remove_b = final_disk.invalidate_account("org/b").unwrap();
        remove_b.commit().unwrap();
        remove_a.commit().unwrap();
        let after_both = DataCache::open(Some(path.clone()), NOW + 70);
        assert!(
            after_both
                .get::<Value>("org-members:org/a", NOW + 70)
                .is_none()
        );
        assert!(
            after_both
                .get::<Value>("org-members:org/b", NOW + 70)
                .is_none()
        );
        assert_eq!(
            after_both
                .get::<Value>("org-teams:org/shared", NOW + 70)
                .unwrap()
                .data,
            json!(["new"])
        );

        // Epoch reload must still reject entries with wrong schema version.
        let tampered = json!({
            "version": SCHEMA_VERSION,
            "entries": {
                "org-teams:org/tampered": {
                    "data": ["bad"],
                    "fetchedAt": NOW + 70,
                    "schemaVersion": SCHEMA_VERSION + 1,
                    "lastAccessedAt": NOW + 70,
                    "serializedBytes": 7
                }
            }
        });
        std::fs::write(&path, serde_json::to_vec(&tampered).unwrap()).unwrap();
        write_epoch_meta(
            &path,
            EpochMeta {
                clear_epoch: 99,
                high_water_ms: NOW + 70,
            },
        )
        .unwrap();
        assert!(
            after_both
                .get::<Value>("org-teams:org/tampered", NOW + 75)
                .is_none(),
            "epoch reload must normalize entries and reject incompatible schema versions"
        );
    }

    #[test]
    fn account_invalidation_waits_out_brief_cross_process_lock_contention() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();
        cache
            .put(generation, "org-repos:org/alice", &json!(["private"]), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(generation, "org-repos:org/bob", &json!(["bob-repo"]), NOW)
            .unwrap()
            .commit()
            .unwrap();

        // Hold the cross-process lock for 300ms (past the default 200ms write timeout).
        let lock_path = path.with_file_name(LOCK_FILE_NAME);
        let holder = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .unwrap();
        assert!(file_lock::acquire(&holder).unwrap());
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(holder);
        });

        cache.invalidate_account_sync("org/alice");
        releaser.join().unwrap();

        let reopened = DataCache::open(Some(path), NOW + 10);
        assert!(
            reopened
                .get::<Value>("org-repos:org/alice", NOW + 10)
                .is_none(),
            "revoked account entries must be removed after brief lock contention"
        );
        assert_eq!(
            reopened
                .get::<Value>("org-repos:org/bob", NOW + 10)
                .unwrap()
                .data,
            json!(["bob-repo"])
        );
    }

    #[test]
    fn stats_include_valid_finance_snapshot_and_reflect_clear_and_resave() {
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
        let quote = QuoteData {
            symbol: "AAPL".into(),
            name: "Apple".into(),
            price: 200.0,
            change: 1.0,
            change_percent: 0.5,
            previous_close: 199.0,
            market_open: true,
        };
        let writer = finance::cache::Writer::shared(&finance_path);
        let ticket = writer.ticket();
        writer
            .save(
                ticket,
                &finance_path,
                &["AAPL".into()],
                std::slice::from_ref(&quote),
                NOW,
            )
            .unwrap();

        let combined = cache.stats(Some(&finance_path), NOW + 1000);
        assert_eq!(combined.entry_count, 2);
        let without_finance = cache.stats(None, NOW + 1000);
        assert_eq!(without_finance.entry_count, 1);
        assert!(combined.total_bytes > without_finance.total_bytes);

        writer.clear(&finance_path).unwrap();
        let after_finance_clear = cache.stats(Some(&finance_path), NOW + 1000);
        assert_eq!(after_finance_clear.entry_count, 1);
        assert_eq!(after_finance_clear.total_bytes, without_finance.total_bytes);

        // A fresh Finance fetch after Clear must appear in Advanced storage stats again.
        let resave_ticket = writer.ticket();
        writer
            .save(
                resave_ticket,
                &finance_path,
                &["AAPL".into()],
                &[quote],
                NOW + 2000,
            )
            .unwrap();
        let after_resave = cache.stats(Some(&finance_path), NOW + 3000);
        assert_eq!(after_resave.entry_count, 2);
        assert!(after_resave.total_bytes > without_finance.total_bytes);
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
        let pull = crate::github::PullSummary {
            target: crate::github::PullRef::new(
                crate::github::RepositoryRef::new("org", "repo").unwrap(),
                42,
            )
            .unwrap(),
            repo_full_name: Some("Org/Repo".into()),
            repository_id: Some(99),
            title: "Safe title".into(),
            author: "octo".into(),
            author_avatar_url: None,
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
            assignee_count: Some(2),
            labels: Vec::new(),
            review_decision: None,
            thread_count: 0,
            threads_resolved: Some(0),
            threads_unresolved: Some(0),
            changed_files: 1,
            assignees: Vec::new(),
            requested_reviewers: Vec::new(),
            latest_reviews: Vec::new(),
            commit_count: None,
            comment_count: None,
            closing_issues: Vec::new(),
        };
        let encoded = serde_json::to_string(&pull).unwrap();
        assert!(!encoded.contains("SECRET PRIVATE BODY"));

        // A complete PullSummary payload passes validation, while tampering only owner fails.
        let mut pull_json = serde_json::to_value(&pull).unwrap();
        cache.put(generation, "pr:org/user:my-prs:d7", &pull_json, NOW);
        assert!(
            cache
                .get::<crate::github::PullSummary>("pr:org/user:my-prs:d7", NOW)
                .is_some()
        );
        pull_json["target"]["repository"]["owner"] = json!("../bad");
        cache.put(generation, "pr:org/user:my-prs:d7", &pull_json, NOW);
        assert!(
            cache
                .get::<crate::github::PullSummary>("pr:org/user:my-prs:d7", NOW)
                .is_none()
        );

        // Team slugs match live GitHub team rules (up to 100 chars, double hyphens allowed).
        let long_slug = "platform--core-engineering-team-with-more-than-thirty-nine-characters";
        let team = crate::github::TeamSummary {
            name: "Platform Core".into(),
            slug: long_slug.into(),
            description: None,
            members: Some(12),
            repositories: Some(4),
            url: Some("https://github.com/orgs/org/teams/platform--core".into()),
        };
        cache.put(generation, "org-teams:org/user", &vec![team], NOW);
        let round_trip = cache
            .get::<Vec<crate::github::TeamSummary>>("org-teams:org/user", NOW)
            .expect("long double-hyphen team slug must round-trip");
        assert_eq!(round_trip.data[0].slug, long_slug);
    }

    #[test]
    fn account_invalidation_evicts_merged_pull_entries_containing_that_account_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();

        let shared_key = "pr:all:team/first+team/second:my-prs:d7";
        let second_only_key = "pr:all:team/second:my-prs:d7";
        cache
            .put(generation, shared_key, &json!({"items": [1, 2]}), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(generation, second_only_key, &json!({"items": [2]}), NOW)
            .unwrap()
            .commit()
            .unwrap();

        cache
            .invalidate_account("team/first")
            .unwrap()
            .commit()
            .unwrap();

        assert!(cache.get::<Value>(shared_key, NOW).is_none());
        assert!(cache.get::<Value>(second_only_key, NOW).is_some());

        // Reopen from disk to confirm merged-key removal was persisted too.
        let reopened = DataCache::open(Some(path), NOW);
        assert!(reopened.get::<Value>(shared_key, NOW).is_none());
        assert!(reopened.get::<Value>(second_only_key, NOW).is_some());
    }

    #[test]
    fn merged_pulls_cache_key_hashes_overlong_fingerprints_and_evicts_on_invalidation() {
        let long_accounts: Vec<String> = (0..10)
            .map(|idx| format!("organization-{idx:02}-long-namespace/username-{idx:02}-long-login"))
            .collect();
        let key = merged_pulls_cache_key(&long_accounts, "needs-review", 7);
        assert!(key.starts_with("pr:all-h:"));
        assert!(key.len() <= MAX_KEY_LEN);
        assert!(is_startup_critical(&key));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();
        cache
            .put(generation, &key, &json!({"items": [1]}), NOW)
            .unwrap()
            .commit()
            .unwrap();
        assert!(cache.get::<Value>(&key, NOW).is_some());

        cache
            .invalidate_account(&long_accounts[0])
            .unwrap()
            .commit()
            .unwrap();
        assert!(cache.get::<Value>(&key, NOW).is_none());
        let reopened = DataCache::open(Some(path), NOW);
        assert!(reopened.get::<Value>(&key, NOW).is_none());
    }

    #[test]
    fn login_invalidation_evicts_disk_only_sibling_organization_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        {
            let seeded = DataCache::open(Some(path.clone()), NOW);
            let generation = seeded.clear_generation();
            seeded
                .put(
                    generation,
                    "org-repos:org-a/alice",
                    &json!({"repos": ["secret"]}),
                    NOW,
                )
                .unwrap()
                .commit()
                .unwrap();
            seeded
                .put(
                    generation,
                    "org-repos:org-b/alice",
                    &json!({"repos": ["b"]}),
                    NOW,
                )
                .unwrap()
                .commit()
                .unwrap();
            seeded
                .put(
                    generation,
                    "org-repos:org-c/bob",
                    &json!({"repos": ["bob"]}),
                    NOW,
                )
                .unwrap()
                .commit()
                .unwrap();
            seeded
                .put(
                    generation,
                    "pr:all:org-a/alice+org-c/bob:my-prs:d7",
                    &json!({"items": [1, 2]}),
                    NOW,
                )
                .unwrap()
                .commit()
                .unwrap();
        }

        // Open a fresh process instance and invalidate login "Alice" (mixed case).
        let cache = DataCache::open(Some(path.clone()), NOW);
        cache.invalidate_login_sync("Alice");

        assert!(cache.get::<Value>("org-repos:org-a/alice", NOW).is_none());
        assert!(cache.get::<Value>("org-repos:org-b/alice", NOW).is_none());
        assert!(
            cache
                .get::<Value>("pr:all:org-a/alice+org-c/bob:my-prs:d7", NOW)
                .is_none()
        );
        assert!(cache.get::<Value>("org-repos:org-c/bob", NOW).is_some());

        let reopened = DataCache::open(Some(path), NOW);
        assert!(
            reopened
                .get::<Value>("org-repos:org-a/alice", NOW)
                .is_none()
        );
        assert!(
            reopened
                .get::<Value>("org-repos:org-b/alice", NOW)
                .is_none()
        );
        assert!(reopened.get::<Value>("org-repos:org-c/bob", NOW).is_some());
    }

    #[test]
    fn seen_prs_repo_counts_and_user_activity_persist_and_evict_on_account_and_login_revocation() {
        let accounts_ab = vec!["org-a/alice".to_string(), "org-b/bob".to_string()];
        let accounts_ba = vec![
            "org-b/bob".to_string(),
            "ORG-A/ALICE".to_string(),
            "org-a/alice".to_string(),
        ];
        let seen_key = seen_prs_cache_key(&accounts_ab, "my-prs");
        assert_eq!(seen_key, seen_prs_cache_key(&accounts_ba, "my-prs"));
        assert!(seen_key.starts_with("seen-prs:my-prs:all-h:"));
        assert!(seen_key.len() <= MAX_KEY_LEN);
        assert!(is_startup_critical(&seen_key));
        assert_eq!(ttl_ms(&seen_key), 30 * DAY_MS);

        let counts_key = repo_counts_cache_key("org-a/alice", "org-a/demo");
        let bob_counts_key = repo_counts_cache_key("org-b/bob", "org-b/demo");
        let activity_key = user_activity_cache_key("org-a/alice", "octocat");
        let bob_activity_key = user_activity_cache_key("org-b/bob", "octocat");
        assert!(is_startup_critical(&counts_key));
        assert_eq!(ttl_ms(&activity_key), DAY_MS);

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let generation = cache.clear_generation();
        cache
            .put(
                generation,
                &seen_key,
                &vec!["https://github.com/org-a/demo/pull/1".to_string()],
                NOW,
            )
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(
                generation,
                &counts_key,
                &CachedRepoCounts {
                    open_issues: Some(4),
                    open_prs: Some(2),
                },
                NOW,
            )
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(
                generation,
                &bob_counts_key,
                &CachedRepoCounts {
                    open_issues: Some(1),
                    open_prs: Some(1),
                },
                NOW,
            )
            .unwrap()
            .commit()
            .unwrap();
        let activity = CachedGitHubRoute::UserActivity {
            page: crate::github::Page {
                items: vec![crate::github::UserEvent {
                    id: "ev-1".into(),
                    kind: "PushEvent".into(),
                    action: None,
                    repository: crate::github::RepositoryRef::new("org-a", "demo").unwrap(),
                    created_at: "2026-10-15T12:00:00Z".into(),
                    title: "Pushed to main".into(),
                    url: Some("https://github.com/org-a/demo".into()),
                }],
                next: None,
                truncated: false,
            },
        };
        cache
            .put(generation, &activity_key, &activity, NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(generation, &bob_activity_key, &activity, NOW)
            .unwrap()
            .commit()
            .unwrap();

        // Reopen from disk and confirm all entries survive restart.
        let reopened = DataCache::open(Some(path.clone()), NOW);
        assert_eq!(
            reopened.get::<Vec<String>>(&seen_key, NOW).unwrap().data,
            vec!["https://github.com/org-a/demo/pull/1".to_string()]
        );
        assert_eq!(
            reopened
                .get::<CachedRepoCounts>(&counts_key, NOW)
                .unwrap()
                .data,
            CachedRepoCounts {
                open_issues: Some(4),
                open_prs: Some(2),
            }
        );
        assert!(
            reopened
                .get::<CachedGitHubRoute>(&activity_key, NOW)
                .is_some()
        );

        // Ordinary GitHub write invalidation evicts alice's data routes while
        // preserving persisted seen-prs tracking across restarts.
        reopened.invalidate_account_data_sync("org-a/alice");
        assert!(
            reopened.get::<Vec<String>>(&seen_key, NOW).is_some(),
            "ordinary GitHub writes must preserve persisted seen-prs snapshots"
        );
        assert!(reopened.get::<CachedRepoCounts>(&counts_key, NOW).is_none());
        assert!(
            reopened
                .get::<CachedGitHubRoute>(&activity_key, NOW)
                .is_none()
        );
        assert!(
            reopened
                .get::<CachedRepoCounts>(&bob_counts_key, NOW)
                .is_some()
        );

        // Repopulate alice's counts/activity, then verify login revocation evicts
        // seen-prs AND alice's entries while preserving bob's.
        let gen_after_write = reopened.clear_generation();
        reopened
            .put(
                gen_after_write,
                &counts_key,
                &CachedRepoCounts {
                    open_issues: Some(4),
                    open_prs: Some(2),
                },
                NOW,
            )
            .unwrap()
            .commit()
            .unwrap();
        reopened
            .put(gen_after_write, &activity_key, &activity, NOW)
            .unwrap()
            .commit()
            .unwrap();

        reopened.invalidate_login_sync("alice");
        assert!(reopened.get::<Vec<String>>(&seen_key, NOW).is_none());
        assert!(reopened.get::<CachedRepoCounts>(&counts_key, NOW).is_none());
        assert!(
            reopened
                .get::<CachedGitHubRoute>(&activity_key, NOW)
                .is_none()
        );
        assert!(
            reopened
                .get::<CachedRepoCounts>(&bob_counts_key, NOW)
                .is_some()
        );
        assert!(
            reopened
                .get::<CachedGitHubRoute>(&bob_activity_key, NOW)
                .is_some()
        );
    }

    #[test]
    fn local_invalidation_does_not_mask_earlier_cross_process_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let process_a = DataCache::open(Some(path.clone()), NOW);
        let process_b = DataCache::open(Some(path), NOW);

        let alice_gen_before = process_a.account_generation("alice@org-a", "alice");
        let full_gen_before = process_a.full_clear_generation();

        // Process B revokes alice@org-a on disk (epoch 0 -> 1).
        process_b.invalidate_account_sync("alice@org-a");

        // Before Process A observes epoch 1, Process A commits an ordinary local
        // invalidation for bob@org-b (epoch 1 -> 2).
        process_a.invalidate_account_data_sync("bob@org-b");

        assert!(
            process_a.full_clear_generation() > full_gen_before,
            "local invalidation must not mask the earlier cross-process revocation"
        );
        assert!(
            matches!(
                process_a.put_for_account(
                    "alice@org-a",
                    "alice",
                    alice_gen_before,
                    "org-repos:alice@org-a",
                    &CachedRepoCounts {
                        open_issues: Some(1),
                        open_prs: Some(1),
                    },
                    NOW + 1_000,
                ),
                PutOutcome::Rejected
            ),
            "in-flight write for the cross-process revoked account must be rejected"
        );
    }

    #[test]
    fn tempo_cache_ttls_and_scope_invalidation_isolate_connections() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(FILE_NAME);
        let cache = DataCache::open(Some(path.clone()), NOW);
        let scope_a = tempo_connection_scope("https://a.atlassian.net", "alice@example.com");
        let scope_b = tempo_connection_scope("https://b.atlassian.net", "alice@example.com");
        assert_ne!(scope_a, scope_b);

        let acct_a = tempo_account_cache_key(&scope_a);
        let issue_a = tempo_issue_cache_key(&scope_a, 17);
        let capex_a = tempo_capex_cache_key(&scope_a, "FIX-17");
        let acct_b = tempo_account_cache_key(&scope_b);
        assert!(is_startup_critical(&acct_a));
        assert!(ttl_ms(&acct_a) > 365 * DAY_MS);
        assert_eq!(ttl_ms(&issue_a), DAY_MS);
        assert_eq!(ttl_ms(&capex_a), DAY_MS);

        let clear_gen = cache.clear_generation();
        cache
            .put(clear_gen, &acct_a, &"acc-a", NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(clear_gen, &issue_a, &"FIX-17", NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(clear_gen, &capex_a, &Some(true), NOW)
            .unwrap()
            .commit()
            .unwrap();
        cache
            .put(clear_gen, &acct_b, &"acc-b", NOW)
            .unwrap()
            .commit()
            .unwrap();

        let reopened = DataCache::open(Some(path), NOW + 1000);
        assert_eq!(
            reopened
                .get::<String>(&acct_a, NOW + 10 * 365 * DAY_MS)
                .unwrap()
                .data,
            "acc-a"
        );
        assert!(reopened.get::<String>(&issue_a, NOW + DAY_MS + 1).is_none());
        assert_eq!(
            reopened
                .get::<Option<bool>>(&capex_a, NOW + 1000)
                .unwrap()
                .data,
            Some(true)
        );

        reopened.invalidate_tempo_scope_sync(&scope_a);
        assert!(reopened.get::<String>(&acct_a, NOW + 2000).is_none());
        assert!(reopened.get::<String>(&issue_a, NOW + 2000).is_none());
        assert!(reopened.get::<Option<bool>>(&capex_a, NOW + 2000).is_none());
        assert_eq!(
            reopened.get::<String>(&acct_b, NOW + 2000).unwrap().data,
            "acc-b"
        );
    }
}
