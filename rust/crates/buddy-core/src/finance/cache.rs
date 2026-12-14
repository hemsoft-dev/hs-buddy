//! The Finance card's quote cache across restarts (`readCache` and
//! `writeCache` in `useFinance.ts`, localStorage `finance:cache`).
//!
//! Electron stores `{quotes, timestamp, version: 3}` after each successful
//! fetch and paints the card from it on mount while it is younger than 15
//! minutes. Native keeps the same document, plus the watchlist the quotes were
//! fetched for, in [`FILE_NAME`] in the app's own cache directory
//! ([`cache_dir`]): never beside the settings, so no cache operation can reach
//! a settings file. Electron's localStorage is not readable here, so an
//! Electron cache does not carry over.
//!
//! - **Written** only for a complete batch: one finite quote for every
//!   watchlist symbol, in watchlist order. Electron also stores a batch in
//!   which some symbols failed; native never records a partial batch, so a
//!   failure leaves the previous complete cache in place.
//! - **Atomically**: through a new uniquely named staging file in the cache
//!   directory, created exclusively, then a rename. It is owner-only on Unix;
//!   on Windows the directory under `%LOCALAPPDATA%` is already per user.
//! - **Never through a link**: a save or clear acts only when the cache's
//!   name is missing or a regular file, checked before every rename attempt
//!   and before the removal; a link, directory or FIFO there is left alone.
//! - **Never with the settings inside**: when the settings file's resolved
//!   folder is the cache directory or inside it, nothing is cached.
//! - **Read** only while younger than [`TTL_MS`], for exactly the watchlist
//!   configured now, and only from a regular file that is not a link (a FIFO
//!   is never opened in a way that can block). A missing, unreadable,
//!   oversized, corrupt or other-version file, or one stamped in the future, is
//!   ignored and never shown as current.
//! - **Ordered off the UI thread**: [`Writer::shared`] gives every dashboard
//!   of the process the same writer, which serializes saves and clears, drops
//!   one requested before a newer one that already ran, and remembers a clear
//!   for the rest of the session.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use super::QuoteData;
use crate::cache_file;
use crate::config::{ConfigError, config_path, strip_bom};

/// The cache file in [`cache_dir`].
pub const FILE_NAME: &str = "finance-quotes.json";
/// An isolated cache directory (smoke runs and tests), read like
/// `BUDDY_CONFIG_PATH`.
pub const CACHE_DIR_ENV: &str = cache_file::CACHE_DIR_ENV;
/// Every staging file of a save starts with this.
const STAGING_PREFIX: &str = ".finance-quotes.";
/// `CACHE_VERSION`.
pub const VERSION: u32 = 3;
/// `CACHE_TTL_MS`: 15 minutes.
pub const TTL_MS: i64 = 15 * 60 * 1000;
/// A file larger than this is ignored, and a cache that would exceed it is
/// not written.
pub const MAX_BYTES: u64 = 256 * 1024;

/// Quotes a cache held, with the epoch millisecond they were fetched at.
#[derive(Debug, Clone, PartialEq)]
pub struct CachedQuotes {
    pub quotes: Vec<QuoteData>,
    pub fetched_at_ms: i64,
}

#[derive(Deserialize)]
struct StoredCache {
    version: u32,
    timestamp: i64,
    symbols: Vec<String>,
    quotes: Vec<QuoteData>,
}

#[derive(Serialize)]
struct CacheBody<'a> {
    quotes: &'a [QuoteData],
    timestamp: i64,
    version: u32,
    symbols: &'a [String],
}

#[derive(Debug, thiserror::Error)]
pub enum SaveError {
    #[error("the quotes are not one complete set for the watchlist")]
    Incomplete,
    #[error("the quote cache would exceed 256 KiB")]
    TooLarge,
    #[error("the quote cache's name is not a regular file, so it was left alone")]
    NotRegular,
    #[error(transparent)]
    Write(#[from] ConfigError),
}

/// The app's cache directory: `BUDDY_CACHE_DIR`, else `Buddy` under
/// `%LOCALAPPDATA%` (Windows), `~/Library/Caches` (macOS), or an absolute
/// `$XDG_CACHE_HOME` or `~/.cache` (elsewhere).
pub fn cache_dir() -> Option<PathBuf> {
    cache_file::cache_dir()
}

/// The cache file for the resolved settings and cache directory
/// ([`path_in`]).
pub fn path() -> Option<PathBuf> {
    if cache_file::is_fixture_environment() && std::env::var_os(CACHE_DIR_ENV).is_none() {
        return None;
    }
    path_in(&cache_dir()?, config_path().ok().as_deref())
}

/// [`FILE_NAME`] in `dir`, or `None` when the settings file `config` lies
/// inside `dir`, so nothing is cached, or `dir` cannot be created.
pub fn path_in(dir: &Path, config: Option<&Path>) -> Option<PathBuf> {
    cache_file::path_in(dir, FILE_NAME, config)
}

/// The validated serialized byte size of a fresh cached quote batch at `path`,
/// or `None` when missing, expired, corrupt, or non-regular.
pub fn cached_bytes(path: &Path, now_ms: i64) -> Option<usize> {
    let body = cache_file::read_bounded(path, MAX_BYTES)?;
    let stored: StoredCache =
        serde_json::from_str(strip_bom(std::str::from_utf8(&body).ok()?)).ok()?;
    let age = now_ms.checked_sub(stored.timestamp)?;
    let usable = stored.version == VERSION
        && (0..TTL_MS).contains(&age)
        && is_complete(&stored.symbols, &stored.quotes);
    if !usable {
        return None;
    }
    serde_json::to_string(&stored.quotes)
        .ok()
        .map(|serialized| serialized.len())
}

/// The cached quotes when the file at `path` holds a complete set for
/// `symbols` fetched less than [`TTL_MS`] before `now_ms`; otherwise `None`.
pub fn load_fresh(path: &Path, symbols: &[String], now_ms: i64) -> Option<CachedQuotes> {
    if symbols.is_empty() {
        return None;
    }
    let body = cache_file::read_bounded(path, MAX_BYTES)?;
    let stored: StoredCache =
        serde_json::from_str(strip_bom(std::str::from_utf8(&body).ok()?)).ok()?;
    let age = now_ms.checked_sub(stored.timestamp)?;
    let usable = stored.version == VERSION
        && (0..TTL_MS).contains(&age)
        && stored.symbols == symbols
        && is_complete(symbols, &stored.quotes);
    usable.then_some(CachedQuotes {
        quotes: stored.quotes,
        fetched_at_ms: stored.timestamp,
    })
}

/// Write `quotes` for `symbols`, fetched at `fetched_at_ms`, atomically
/// (a new staging file, then a rename). Anything but one complete set is
/// refused before the file is touched.
pub fn save(
    path: &Path,
    symbols: &[String],
    quotes: &[QuoteData],
    fetched_at_ms: i64,
) -> Result<(), SaveError> {
    if !is_complete(symbols, quotes) {
        return Err(SaveError::Incomplete);
    }
    let body = serde_json::to_string(&CacheBody {
        quotes,
        timestamp: fetched_at_ms,
        version: VERSION,
        symbols,
    })
    .map_err(|_| SaveError::Incomplete)?;
    if body.len() as u64 > MAX_BYTES {
        return Err(SaveError::TooLarge);
    }
    cache_file::write_atomic(path, STAGING_PREFIX, body.as_bytes()).map_err(|err| match err {
        cache_file::WriteError::NotRegular => SaveError::NotRegular,
        cache_file::WriteError::Write(config) => SaveError::Write(config),
    })
}

/// Delete the cache (Clear Cache). A missing file is already cleared; a name
/// that is not a regular file (a link included) is left alone and reported.
/// The removal unlinks the name itself and never follows a link.
pub fn remove(path: &Path) -> std::io::Result<()> {
    cache_file::remove_regular(path)
}

/// One quote per symbol, in order, with only finite numbers.
fn is_complete(symbols: &[String], quotes: &[QuoteData]) -> bool {
    !symbols.is_empty()
        && quotes.len() == symbols.len()
        && quotes.iter().zip(symbols).all(|(quote, symbol)| {
            quote.symbol == *symbol
                && [
                    quote.price,
                    quote.change,
                    quote.change_percent,
                    quote.previous_close,
                ]
                .iter()
                .all(|value| value.is_finite())
        })
}

/// Whether a [`Writer`] request ran or was dropped for a newer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Applied,
    Superseded,
}

/// Orders the cache's saves and clears when they run off the UI thread.
/// Each takes a [`ticket`](Self::ticket) when it is requested and runs later
/// with it. Runs are serialized, and one whose ticket is older than the newest
/// that already ran is dropped, so a slow earlier save can neither replace a
/// newer cache nor bring back a cleared one.
#[derive(Clone, Default)]
pub struct Writer {
    state: Arc<WriterState>,
}

#[derive(Default)]
struct WriterState {
    issued: AtomicU64,
    /// The newest ticket that ran; held while a request runs.
    applied: Mutex<u64>,
    /// A clear was attempted this session (prevents restoring pre-clear quotes).
    cleared: AtomicBool,
    /// Set when a clear failed to remove the file on disk; reset once a newer
    /// save succeeds so storage stats count fresh post-clear saves.
    stale_on_disk: AtomicBool,
}

/// One writer per cache file for the whole process.
static SHARED: LazyLock<Mutex<HashMap<PathBuf, Writer>>> = LazyLock::new(Default::default);

impl Writer {
    /// The process's writer for the cache at `path`, so every dashboard (a
    /// macOS window reopened after the last one closed included) shares one
    /// order and one cleared state.
    pub fn shared(path: &Path) -> Self {
        SHARED
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(path.to_path_buf())
            .or_default()
            .clone()
    }

    /// The next ticket, in request order.
    pub fn ticket(&self) -> u64 {
        self.state.issued.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// [`save`] unless a newer request already ran.
    pub fn save(
        &self,
        ticket: u64,
        path: &Path,
        symbols: &[String],
        quotes: &[QuoteData],
        fetched_at_ms: i64,
    ) -> Result<Outcome, SaveError> {
        self.apply(ticket, || {
            let res = save(path, symbols, quotes, fetched_at_ms);
            if res.is_ok() {
                self.state.stale_on_disk.store(false, Ordering::SeqCst);
            }
            res
        })
        .map_or(Ok(Outcome::Superseded), |saved| {
            saved.map(|()| Outcome::Applied)
        })
    }

    /// [`remove`] now, with a new ticket: after any request already running,
    /// and before every one requested earlier that has not run yet. Whatever
    /// it does, the session counts the cache as cleared ([`cleared`](Self::cleared)).
    pub fn clear(&self, path: &Path) -> std::io::Result<Outcome> {
        self.state.cleared.store(true, Ordering::SeqCst);
        self.apply(self.ticket(), || {
            let res = remove(path);
            self.state
                .stale_on_disk
                .store(res.is_err(), Ordering::SeqCst);
            res
        })
        .map_or(Ok(Outcome::Superseded), |removed| {
            removed.map(|()| Outcome::Applied)
        })
    }

    /// Whether a clear was attempted this session, so the saved quotes are not
    /// restored again until Buddy restarts.
    pub fn cleared(&self) -> bool {
        self.state.cleared.load(Ordering::SeqCst)
    }

    /// Whether an undeleted pre-clear quote file should be omitted from storage
    /// stats until a newer save replaces it.
    pub fn stats_suppressed(&self) -> bool {
        self.state.stale_on_disk.load(Ordering::SeqCst)
    }

    fn apply<T>(&self, ticket: u64, request: impl FnOnce() -> T) -> Option<T> {
        let mut applied = self
            .state
            .applied
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if ticket <= *applied {
            return None;
        }
        *applied = ticket;
        Some(request())
    }
}
