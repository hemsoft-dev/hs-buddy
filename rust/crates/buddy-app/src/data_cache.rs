//! Process-wide native disk data cache and shared GitHub HTTP clients,
//! initialized synchronously before the first window renders.

use std::path::PathBuf;
use std::sync::Arc;

use buddy_core::data_cache::{DataCache, DiskWrite, StorageStats};
use buddy_core::finance;
use buddy_core::github::GitHubClients;
use gpui_kit::{App, Global};

pub(crate) struct AppDataCache {
    pub cache: Arc<DataCache>,
    finance_path: Option<PathBuf>,
}

impl Global for AppDataCache {}

pub(crate) struct SharedGitHubClients(pub GitHubClients);

impl Global for SharedGitHubClients {}

/// Initialize the native data cache synchronously from disk before window
/// construction so startup views hydrate without a loading flash.
pub(crate) fn init(cx: &mut App) {
    let cache = Arc::new(DataCache::init());
    let finance_path = finance::cache::path();
    let clients = GitHubClients::configured().with_data_cache(cache.clone());
    cx.set_global(AppDataCache {
        cache,
        finance_path,
    });
    cx.set_global(SharedGitHubClients(clients));
}

#[cfg(test)]
pub(crate) fn install_for_test(
    cache: Arc<DataCache>,
    finance_path: Option<PathBuf>,
    clients: GitHubClients,
    cx: &mut App,
) {
    let clients = clients.with_data_cache(cache.clone());
    cx.set_global(AppDataCache {
        cache,
        finance_path,
    });
    cx.set_global(SharedGitHubClients(clients));
}

pub(crate) fn cache(cx: &App) -> Option<Arc<DataCache>> {
    cx.try_global::<AppDataCache>()
        .map(|global| global.cache.clone())
}

pub(crate) fn github_clients(cx: &App) -> GitHubClients {
    cx.try_global::<SharedGitHubClients>()
        .map(|global| global.0.clone())
        .unwrap_or_else(GitHubClients::configured)
}

/// Persist a staged ticket-ordered write off the UI thread.
pub(crate) fn persist(write: Option<DiskWrite>, cx: &App) {
    let Some(write) = write else {
        return;
    };
    cx.background_executor()
        .spawn(async move {
            if let Err(err) = write.commit() {
                log::warn!("native data cache was not saved: {err}");
            }
        })
        .detach();
}

/// Clear the process-wide data cache and delete `native-data-cache.json`.
pub(crate) fn clear(cx: &App) -> Result<(), String> {
    match cx.try_global::<AppDataCache>() {
        Some(global) => global.cache.clear(),
        None => Ok(()),
    }
}

/// Validated storage stats for Settings > Advanced (`native-data-cache.json`
/// plus `finance-quotes.json` when present and not cleared this session).
pub(crate) fn storage_stats(cx: &App) -> StorageStats {
    let now_ms = jiff::Timestamp::now().as_millisecond();
    match cx.try_global::<AppDataCache>() {
        Some(global) => global.cache.stats(global.finance_path.as_deref(), now_ms),
        None => StorageStats::default(),
    }
}
