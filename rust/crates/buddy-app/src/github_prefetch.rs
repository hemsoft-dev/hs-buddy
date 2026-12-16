//! Shared startup prefetch, background refresh, sidebar badge metadata, and
//! unseen-PR tracking (`seen-prs:*`) for GitHub PR lists and organization
//! repositories.
//!
//! One [`GitHubPrefetch`] entity is owned by the shell and shared between
//! `DashboardView` and `GitHubView`, reusing the process-wide `DataCache` and
//! `GitHubClients` so neither side duplicates requests.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use buddy_core::config::{GitHubConfig, PrConfig};
use buddy_core::data_cache::{
    CachedActivePrs, CachedGitHubRoute, DataCache, merged_pulls_cache_key, seen_prs_cache_key,
};
use buddy_core::github::{AccountScope, GitHubClients, GitHubError, PrMode};
use gpui_kit::{App, Context, EventEmitter};

use crate::dashboard::SyncStatus;
use crate::github_view::data::{self, Route};
use crate::runtime::Runtime;
use crate::settings::Settings;

/// Modes that track unseen ("new") PR indicators, matching `useNewPRIndicator.ts`.
pub(crate) const TRACKED_UNSEEN_MODES: [PrMode; 2] = [PrMode::MyPrs, PrMode::NeedsReview];

/// Electron's exact sidebar ordering (`useSidebarPRTree.ts`).
pub(crate) const SIDEBAR_PR_MODES: [PrMode; 4] = [
    PrMode::MyPrs,
    PrMode::NeedsReview,
    PrMode::NeedANudge,
    PrMode::RecentlyMerged,
];

/// Emitted whenever counts, unseen badges, sync status, or cached PR data changes,
/// or when background prefetch detects an authentication/access revocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GitHubPrefetchEvent {
    Updated,
    Revoked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModeSnapshot {
    pub count: usize,
    /// Sorted, deduplicated canonical PR web URLs (`PullRef::web_url()`).
    pub urls: Vec<String>,
    pub fetched_at_ms: i64,
    /// True only when the list loaded with zero warnings and `truncated == false`.
    pub complete: bool,
    /// `DataCache::clear_generation()` when this snapshot was hydrated or fetched.
    pub clear_gen: u64,
    /// Accounts whose data may be represented in this snapshot (used to purge
    /// only snapshots containing a revoked account while retaining healthy ones).
    pub source_accounts: HashSet<AccountScope>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ModeBadgeInfo {
    pub count: usize,
    pub unseen: usize,
    pub fetched_at_ms: i64,
}

pub(crate) struct ForegroundPullLoad<'a> {
    pub accounts: &'a [AccountScope],
    pub days: u32,
    pub mode: PrMode,
    pub count: usize,
    pub urls: Vec<String>,
    pub complete: bool,
    pub clear_gen: u64,
}

pub(crate) struct GitHubPrefetch {
    clients: GitHubClients,
    cache: Option<Arc<DataCache>>,
    config_generation: u64,
    seen_full_clear_gen: u64,
    inputs: Option<(Vec<AccountScope>, u32)>,
    modes: HashMap<PrMode, ModeSnapshot>,
    mode_attempted_at: HashMap<PrMode, i64>,
    mode_errors: HashMap<PrMode, String>,
    repo_attempted_at: HashMap<AccountScope, i64>,
    repo_errors: HashMap<AccountScope, String>,
    seen: HashMap<PrMode, HashSet<String>>,
    pending_seen_marks: HashSet<PrMode>,
    unseen_urls: HashMap<PrMode, HashSet<String>>,
    in_flight_modes: HashSet<PrMode>,
    foreground_modes: HashSet<PrMode>,
    skipped_startup_modes: HashSet<PrMode>,
    mode_generation: HashMap<PrMode, u64>,
    in_flight_repos: HashSet<AccountScope>,
    foreground_repos: HashSet<AccountScope>,
    repo_generation: HashMap<AccountScope, u64>,
    repo_commit_seq: HashMap<AccountScope, u64>,
    org_repos_fetched_at: HashMap<AccountScope, i64>,
    active_prs_total: Option<u64>,
    active_prs_error: Option<String>,
    active_prs_attempted: Option<Instant>,
    active_prs_refreshed: Option<Instant>,
    initial_prefetch_done: bool,
    #[cfg(test)]
    suppress_io: bool,
}

impl EventEmitter<GitHubPrefetchEvent> for GitHubPrefetch {}

fn configured_accounts(github: &GitHubConfig) -> Vec<AccountScope> {
    let mut seen = HashSet::new();
    github
        .accounts
        .iter()
        .filter_map(|account| AccountScope::from_account(account).ok())
        .filter(|scope| seen.insert(scope.key()))
        .collect()
}

fn clamped_merged_days(pr: &PrConfig) -> u32 {
    pr.recently_merged_days.clamp(1.0, 3650.0) as u32
}

fn interval_duration(pr: &PrConfig) -> Duration {
    let seconds = if pr.refresh_interval.is_finite() {
        (pr.refresh_interval * 60.0).clamp(60.0, 86_400.0)
    } else {
        900.0
    };
    Duration::from_secs_f64(seconds)
}

fn interval_ms(pr: &PrConfig) -> i64 {
    interval_duration(pr).as_millis() as i64
}

fn account_keys(accounts: &[AccountScope]) -> Vec<String> {
    accounts.iter().map(AccountScope::key).collect()
}

fn dashboard_active_prs_key(accounts: &[AccountScope], days: u32) -> String {
    let mut scopes = account_keys(accounts);
    scopes.sort();
    scopes.dedup();
    format!("dashboard:active-prs:{}:d{days}", scopes.join(","))
}

fn canonical_sorted_urls(urls: impl IntoIterator<Item = String>) -> Vec<String> {
    urls.into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn now_epoch_ms() -> i64 {
    jiff::Timestamp::now().as_millisecond()
}

fn is_tracked_mode(mode: PrMode) -> bool {
    TRACKED_UNSEEN_MODES.contains(&mode)
}

impl GitHubPrefetch {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            clients: crate::data_cache::github_clients(cx),
            cache: crate::data_cache::cache(cx),
            config_generation: 0,
            seen_full_clear_gen: 0,
            inputs: None,
            modes: HashMap::new(),
            mode_attempted_at: HashMap::new(),
            mode_errors: HashMap::new(),
            repo_attempted_at: HashMap::new(),
            repo_errors: HashMap::new(),
            seen: HashMap::new(),
            pending_seen_marks: HashSet::new(),
            unseen_urls: HashMap::new(),
            in_flight_modes: HashSet::new(),
            foreground_modes: HashSet::new(),
            skipped_startup_modes: HashSet::new(),
            mode_generation: HashMap::new(),
            in_flight_repos: HashSet::new(),
            foreground_repos: HashSet::new(),
            repo_generation: HashMap::new(),
            repo_commit_seq: HashMap::new(),
            org_repos_fetched_at: HashMap::new(),
            active_prs_total: None,
            active_prs_error: None,
            active_prs_attempted: None,
            active_prs_refreshed: None,
            initial_prefetch_done: false,
            #[cfg(test)]
            suppress_io: false,
        };
        this.hydrate(cx);
        this.start_refresh_loop(cx);
        this
    }

    #[cfg(test)]
    pub(crate) fn with_test_deps(
        clients: GitHubClients,
        cache: Option<Arc<DataCache>>,
        suppress_io: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            clients,
            cache,
            config_generation: 0,
            seen_full_clear_gen: 0,
            inputs: None,
            modes: HashMap::new(),
            mode_attempted_at: HashMap::new(),
            mode_errors: HashMap::new(),
            repo_attempted_at: HashMap::new(),
            repo_errors: HashMap::new(),
            seen: HashMap::new(),
            pending_seen_marks: HashSet::new(),
            unseen_urls: HashMap::new(),
            in_flight_modes: HashSet::new(),
            foreground_modes: HashSet::new(),
            skipped_startup_modes: HashSet::new(),
            mode_generation: HashMap::new(),
            in_flight_repos: HashSet::new(),
            foreground_repos: HashSet::new(),
            repo_generation: HashMap::new(),
            repo_commit_seq: HashMap::new(),
            org_repos_fetched_at: HashMap::new(),
            active_prs_total: None,
            active_prs_error: None,
            active_prs_attempted: None,
            active_prs_refreshed: None,
            initial_prefetch_done: false,
            suppress_io,
        };
        this.hydrate(cx);
        this
    }

    fn start_refresh_loop(&self, cx: &mut Context<Self>) {
        #[cfg(test)]
        if self.suppress_io {
            return;
        }
        if !cx.has_global::<Runtime>() {
            return;
        }
        // Match Electron's 30-second staleness check (`usePrefetch.ts:236`) while
        // keeping initial prefetch immediate even when `autoRefresh` is false.
        let weak = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.prefetch_if_stale(false, false, cx);
            });
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(30))
                    .await;
                if weak
                    .update(cx, |this, cx| {
                        this.sync_cross_process_epoch(cx);
                        let auto_refresh = Settings::global(cx).config.pr.auto_refresh;
                        if auto_refresh {
                            this.prefetch_if_stale(false, true, cx);
                        } else {
                            // Still reconcile config changes and repaint countdown tooltips.
                            if this.reconcile(cx) {
                                this.prefetch_if_stale(false, false, cx);
                            }
                            cx.emit(GitHubPrefetchEvent::Updated);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
    }

    fn current_cache(&self, cx: &App) -> Option<Arc<DataCache>> {
        self.cache.clone().or_else(|| crate::data_cache::cache(cx))
    }

    /// Detect cross-process cache clears or account evictions even when
    /// `autoRefresh` is disabled, purging stale in-memory state and notifying
    /// open views to drop private rows. Ordinary local GitHub writes do not
    /// bump `full_clear_generation`, preserving PR badges and dashboard totals.
    fn sync_cross_process_epoch(&mut self, cx: &mut Context<Self>) {
        let Some(cache) = self.current_cache(cx) else {
            return;
        };
        let full_clear_gen = cache.full_clear_generation();
        if full_clear_gen == self.seen_full_clear_gen {
            return;
        }
        self.seen_full_clear_gen = full_clear_gen;
        self.clients.clear();
        self.modes.clear();
        self.seen.clear();
        self.unseen_urls.clear();
        self.skipped_startup_modes.clear();
        self.org_repos_fetched_at.clear();
        self.active_prs_total = None;
        self.hydrate_current(cx);
        cx.emit(GitHubPrefetchEvent::Revoked);
    }

    /// Synchronize configured accounts and `recently_merged_days`, clearing
    /// stale state and re-hydrating from disk cache when inputs change.
    /// Returns `true` if inputs changed.
    pub(crate) fn reconcile(&mut self, cx: &App) -> bool {
        let config = &Settings::global(cx).config;
        let accounts = configured_accounts(&config.github);
        let days = clamped_merged_days(&config.pr);
        let next_inputs = (accounts, days);
        if self.inputs.as_ref() == Some(&next_inputs) {
            return false;
        }
        if let Some((previous_accounts, _)) = &self.inputs {
            let cache = self.current_cache(cx);
            for removed in previous_accounts
                .iter()
                .filter(|acct| !next_inputs.0.contains(acct))
            {
                self.clients
                    .for_account(removed.clone())
                    .invalidate_memory();
                if let Some(cache) = &cache {
                    let write = cache.invalidate_account(&removed.key());
                    crate::data_cache::persist(write, cx);
                }
            }
        }
        self.config_generation = self.config_generation.wrapping_add(1);
        self.modes.clear();
        self.mode_attempted_at.clear();
        self.mode_errors.clear();
        self.repo_attempted_at.clear();
        self.repo_errors.clear();
        self.seen.clear();
        self.pending_seen_marks.clear();
        self.unseen_urls.clear();
        self.in_flight_modes.clear();
        self.foreground_modes.clear();
        self.skipped_startup_modes.clear();
        self.mode_generation.clear();
        self.in_flight_repos.clear();
        self.foreground_repos.clear();
        self.repo_generation.clear();
        self.org_repos_fetched_at.clear();
        self.active_prs_total = None;
        self.active_prs_error = None;
        self.active_prs_attempted = None;
        self.active_prs_refreshed = None;
        self.initial_prefetch_done = false;
        self.inputs = Some(next_inputs);
        self.hydrate_current(cx);
        true
    }

    /// Hydrate cached PR lists, `seen-prs:*` snapshots, org-repo timestamps,
    /// and dashboard active-PR totals synchronously from disk before first render.
    pub(crate) fn hydrate(&mut self, cx: &App) {
        let config = &Settings::global(cx).config;
        self.inputs = Some((
            configured_accounts(&config.github),
            clamped_merged_days(&config.pr),
        ));
        self.hydrate_current(cx);
    }

    fn hydrate_current(&mut self, cx: &App) {
        let Some(cache) = self.current_cache(cx) else {
            return;
        };
        self.seen_full_clear_gen = cache.full_clear_generation();
        let Some((accounts, days)) = self.inputs.clone() else {
            return;
        };
        if accounts.is_empty() {
            return;
        }
        let keys = account_keys(&accounts);
        let now_ms = now_epoch_ms();
        let clear_gen = cache.clear_generation();

        for mode in PrMode::ALL {
            let key = merged_pulls_cache_key(&keys, mode.key(), days);
            let cached = cache.get::<CachedGitHubRoute>(&key, now_ms).or_else(|| {
                (accounts.len() == 1).then(|| {
                    let legacy = format!("pr:{}:{}:d{days}", accounts[0].key(), mode.key());
                    cache.get::<CachedGitHubRoute>(&legacy, now_ms)
                })?
            });
            let Some(entry) = cached else {
                continue;
            };
            let (urls, count, truncated) = match entry.data {
                CachedGitHubRoute::MergedPulls {
                    items, truncated, ..
                } => {
                    let count = items.len();
                    let urls = canonical_sorted_urls(
                        items.into_iter().map(|item| item.pull.target.web_url()),
                    );
                    (urls, count, truncated)
                }
                CachedGitHubRoute::Pulls {
                    items, truncated, ..
                } => {
                    let count = items.len();
                    let urls =
                        canonical_sorted_urls(items.into_iter().map(|pull| pull.target.web_url()));
                    (urls, count, truncated)
                }
                _ => continue,
            };
            self.modes.insert(
                mode,
                ModeSnapshot {
                    count,
                    urls,
                    fetched_at_ms: entry.fetched_at_ms,
                    complete: !truncated,
                    clear_gen,
                    source_accounts: accounts.iter().cloned().collect(),
                },
            );
        }

        for mode in TRACKED_UNSEEN_MODES {
            let seen_key = seen_prs_cache_key(&keys, mode.key());
            if let Some(entry) = cache.get::<Vec<String>>(&seen_key, now_ms) {
                self.seen
                    .insert(mode, entry.data.into_iter().collect::<HashSet<_>>());
            } else if let Some(snapshot) = self.modes.get(&mode)
                && snapshot.complete
            {
                // First-launch UX: seed from the first complete hydrated list so
                // existing PRs do not trigger false unseen badges on first load.
                let seeded = snapshot.urls.clone();
                self.seen
                    .insert(mode, seeded.iter().cloned().collect::<HashSet<_>>());
                let write = cache.put(clear_gen, seen_key, &seeded, now_ms);
                crate::data_cache::persist(write, cx);
            }
        }
        self.recompute_unseen();

        for account in &accounts {
            let repo_key = format!("org-repos:{}", account.key());
            if let Some(entry) = cache.get::<CachedGitHubRoute>(&repo_key, now_ms) {
                self.org_repos_fetched_at
                    .insert(account.clone(), entry.fetched_at_ms);
            }
        }

        let active_key = dashboard_active_prs_key(&accounts, days);
        if let Some(entry) = cache.get::<CachedActivePrs>(&active_key, now_ms) {
            let age =
                Duration::from_millis(now_ms.saturating_sub(entry.fetched_at_ms).unsigned_abs());
            self.active_prs_total = Some(entry.data.total);
            self.active_prs_refreshed = Instant::now().checked_sub(age);
        } else if let Some(derived) = self.derived_complete_total(Some(clear_gen)) {
            self.active_prs_total = Some(derived);
            let oldest_ms = self
                .modes
                .values()
                .map(|m| m.fetched_at_ms)
                .min()
                .unwrap_or(now_ms);
            let age = Duration::from_millis(now_ms.saturating_sub(oldest_ms).unsigned_abs());
            self.active_prs_refreshed = Instant::now().checked_sub(age);
        }
    }

    fn derived_complete_total(&self, required_clear_gen: Option<u64>) -> Option<u64> {
        if !self.mode_errors.is_empty() {
            return None;
        }
        let mut total = 0u64;
        for mode in PrMode::ALL {
            let snapshot = self.modes.get(&mode)?;
            if !snapshot.complete {
                return None;
            }
            if let Some(required) = required_clear_gen
                && snapshot.clear_gen != required
            {
                return None;
            }
            total += snapshot.count as u64;
        }
        Some(total)
    }

    fn recompute_unseen(&mut self) {
        self.unseen_urls.clear();
        for mode in TRACKED_UNSEEN_MODES {
            let Some(seen) = self.seen.get(&mode) else {
                continue;
            };
            let Some(snapshot) = self.modes.get(&mode) else {
                continue;
            };
            let unseen: HashSet<String> = snapshot
                .urls
                .iter()
                .filter(|url| !seen.contains(*url))
                .cloned()
                .collect();
            if !unseen.is_empty() {
                self.unseen_urls.insert(mode, unseen);
            }
        }
    }

    /// Clear all cached badges, seen-tracking state, totals, and in-flight
    /// coalescing markers (called from Settings > Advanced > Clear cache).
    pub(crate) fn clear(&mut self, cx: &mut Context<Self>) {
        self.config_generation = self.config_generation.wrapping_add(1);
        if let Some(cache) = self.current_cache(cx) {
            self.seen_full_clear_gen = cache.full_clear_generation();
        }
        self.clients.clear();
        self.modes.clear();
        self.mode_attempted_at.clear();
        self.mode_errors.clear();
        self.repo_attempted_at.clear();
        self.repo_errors.clear();
        self.seen.clear();
        self.pending_seen_marks.clear();
        self.unseen_urls.clear();
        self.in_flight_modes.clear();
        self.foreground_modes.clear();
        self.skipped_startup_modes.clear();
        self.mode_generation.clear();
        self.in_flight_repos.clear();
        self.foreground_repos.clear();
        self.repo_generation.clear();
        self.org_repos_fetched_at.clear();
        self.active_prs_total = None;
        self.active_prs_error = None;
        self.active_prs_attempted = None;
        self.active_prs_refreshed = None;
        self.initial_prefetch_done = false;
        cx.emit(GitHubPrefetchEvent::Updated);
    }

    /// Trigger a startup or periodic background prefetch of stale PR lists and
    /// organization repositories. With `force == true`, forces a live refresh
    /// of every configured PR mode and org repository list.
    pub(crate) fn refresh(&mut self, force: bool, cx: &mut Context<Self>) {
        self.prefetch_if_stale(force, false, cx);
    }

    fn prefetch_if_stale(&mut self, force: bool, periodic: bool, cx: &mut Context<Self>) {
        #[cfg(test)]
        if self.suppress_io {
            return;
        }
        if !cx.has_global::<Runtime>() {
            return;
        }
        self.reconcile(cx);
        let config = &Settings::global(cx).config;
        let pr = config.pr.clone();
        let Some((accounts, days)) = self.inputs.clone() else {
            return;
        };
        if accounts.is_empty() {
            return;
        }
        if periodic && !pr.auto_refresh {
            return;
        }
        if !force && !periodic && self.initial_prefetch_done {
            return;
        }
        if !periodic {
            self.initial_prefetch_done = true;
        }

        let now_ms = now_epoch_ms();
        let stale_ms = interval_ms(&pr);
        let config_gen = self.config_generation;
        let cache = self.current_cache(cx);
        let clear_gen = cache.as_ref().map(|c| c.clear_generation()).unwrap_or(0);
        let keys = account_keys(&accounts);
        let mut started_any_pr = false;

        for mode in PrMode::ALL {
            let cooled_down = !force
                && self
                    .mode_attempted_at
                    .get(&mode)
                    .is_some_and(|at| now_ms.saturating_sub(*at) < stale_ms);
            let fresh = !force
                && !self.mode_errors.contains_key(&mode)
                && self.modes.get(&mode).is_some_and(|m| {
                    m.complete && now_ms.saturating_sub(m.fetched_at_ms) < stale_ms
                });
            if fresh || cooled_down || self.in_flight_modes.contains(&mode) {
                continue;
            }
            if self.foreground_modes.contains(&mode) {
                if !periodic {
                    self.skipped_startup_modes.insert(mode);
                }
                continue;
            }
            self.skipped_startup_modes.remove(&mode);
            self.mode_attempted_at.insert(mode, now_ms);
            self.mode_errors.remove(&mode);
            self.in_flight_modes.insert(mode);
            let mode_gen = {
                let entry = self.mode_generation.entry(mode).or_insert(0);
                *entry = entry.wrapping_add(1);
                *entry
            };
            started_any_pr = true;
            let clients = self.clients.clone();
            let start_rev_gen = clients.revocation_generation();
            let accounts_for_mode = accounts.clone();
            let cache_key = merged_pulls_cache_key(&keys, mode.key(), days);
            let rx = Runtime::global(cx).spawn(async move {
                data::load_pulls_with_cache(clients, accounts_for_mode, mode, force, days).await
            });
            let accounts_check = accounts.clone();
            let cache_clone = cache.clone();
            cx.spawn(async move |this, cx| {
                let Ok(outcome) = rx.await else {
                    let _ = this.update(cx, |this, cx| {
                        if this.config_generation == config_gen
                            && this.mode_generation.get(&mode).copied() == Some(mode_gen)
                        {
                            this.in_flight_modes.remove(&mode);
                            cx.emit(GitHubPrefetchEvent::Updated);
                        }
                    });
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.config_generation != config_gen
                        || this.mode_generation.get(&mode).copied() != Some(mode_gen)
                    {
                        return;
                    }
                    this.in_flight_modes.remove(&mode);
                    let completed_ms = now_epoch_ms();
                    match outcome {
                        Ok((page_data, cached_route, revoked)) => {
                            let concurrent_revocation = accounts_check.iter().any(|acct| {
                                !revoked.contains(acct)
                                    && this.clients.is_revoked_since(acct, start_rev_gen)
                            });
                            if concurrent_revocation {
                                if let Some(cache) = &cache_clone
                                    && !this.clients.has_data_cache()
                                {
                                    for acct in &revoked {
                                        let write = cache.invalidate_account(&acct.key());
                                        crate::data_cache::persist(write, cx);
                                    }
                                }
                                this.purge_after_revocation(cx);
                                return;
                            }
                            if !revoked.is_empty() {
                                if let Some(cache) = &cache_clone
                                    && !this.clients.has_data_cache()
                                {
                                    for acct in &revoked {
                                        let write = cache.invalidate_account(&acct.key());
                                        crate::data_cache::persist(write, cx);
                                    }
                                }
                                let urls = canonical_sorted_urls(page_data.rows.iter().filter_map(
                                    |row| row.listed.as_ref().map(|listed| listed.target.web_url()),
                                ));
                                let post_gen = cache_clone
                                    .as_ref()
                                    .map(|c| c.clear_generation())
                                    .unwrap_or(clear_gen);
                                let healthy_accounts: HashSet<AccountScope> = accounts_check
                                    .iter()
                                    .filter(|acct| !revoked.contains(*acct))
                                    .cloned()
                                    .collect();
                                this.apply_partial_revocation(
                                    mode,
                                    ModeSnapshot {
                                        count: page_data.rows.len(),
                                        urls,
                                        fetched_at_ms: completed_ms,
                                        complete: false,
                                        clear_gen: post_gen,
                                        source_accounts: healthy_accounts,
                                    },
                                    &revoked,
                                    cx,
                                );
                                return;
                            }
                            if cache_clone
                                .as_ref()
                                .is_some_and(|c| c.clear_generation() != clear_gen)
                            {
                                cx.emit(GitHubPrefetchEvent::Updated);
                                return;
                            }
                            let complete = cached_route.is_some()
                                && !matches!(
                                    cached_route,
                                    Some(CachedGitHubRoute::MergedPulls {
                                        truncated: true,
                                        ..
                                    })
                                );
                            if let (Some(cache), Some(cached)) = (&cache_clone, cached_route) {
                                let write = cache.put(clear_gen, cache_key, &cached, completed_ms);
                                if (cache.is_persistent() && write.is_none())
                                    || cache.clear_generation() != clear_gen
                                {
                                    cx.emit(GitHubPrefetchEvent::Updated);
                                    return;
                                }
                                crate::data_cache::persist(write, cx);
                            }
                            let urls =
                                canonical_sorted_urls(page_data.rows.iter().filter_map(|row| {
                                    row.listed.as_ref().map(|listed| listed.target.web_url())
                                }));
                            this.apply_mode_snapshot(
                                mode,
                                ModeSnapshot {
                                    count: page_data.rows.len(),
                                    urls,
                                    fetched_at_ms: completed_ms,
                                    complete,
                                    clear_gen,
                                    source_accounts: accounts_check.iter().cloned().collect(),
                                },
                                Some(clear_gen),
                                cx,
                            );
                        }
                        Err(err) => {
                            let is_revocation = !err.revoked_accounts.is_empty()
                                || matches!(
                                    err.error,
                                    GitHubError::Authentication
                                        | GitHubError::Denied
                                        | GitHubError::CliUnavailable
                                        | GitHubError::NotFound
                                );
                            if let Some(cache) = &cache_clone
                                && !this.clients.has_data_cache()
                            {
                                for acct in &err.revoked_accounts {
                                    let write = cache.invalidate_account(&acct.key());
                                    crate::data_cache::persist(write, cx);
                                }
                            }
                            if is_revocation {
                                this.purge_after_revocation(cx);
                                this.mode_errors.insert(mode, err.error.to_string());
                                this.active_prs_error = Some(err.error.to_string());
                                cx.emit(GitHubPrefetchEvent::Updated);
                                return;
                            }
                            if cache_clone
                                .as_ref()
                                .is_some_and(|c| c.clear_generation() != clear_gen)
                            {
                                cx.emit(GitHubPrefetchEvent::Updated);
                                return;
                            }
                            this.mode_errors.insert(mode, err.error.to_string());
                            this.recompute_active_prs_total(Some(clear_gen), cx);
                            cx.emit(GitHubPrefetchEvent::Updated);
                        }
                    }
                });
            })
            .detach();
        }

        if started_any_pr {
            self.active_prs_attempted = Some(Instant::now());
            cx.emit(GitHubPrefetchEvent::Updated);
        } else if self.active_prs_attempted.is_none() {
            self.active_prs_attempted = Some(Instant::now());
        }

        // Prefetch first page of org repositories for each unique configured account.
        for account in accounts {
            let cooled_down = !force
                && self
                    .repo_attempted_at
                    .get(&account)
                    .is_some_and(|at| now_ms.saturating_sub(*at) < stale_ms);
            let fresh = !force
                && !self.repo_errors.contains_key(&account)
                && self
                    .org_repos_fetched_at
                    .get(&account)
                    .is_some_and(|at| now_ms.saturating_sub(*at) < stale_ms);
            if fresh
                || cooled_down
                || self.in_flight_repos.contains(&account)
                || self.foreground_repos.contains(&account)
            {
                continue;
            }
            self.repo_attempted_at.insert(account.clone(), now_ms);
            self.repo_errors.remove(&account);
            self.in_flight_repos.insert(account.clone());
            let repo_gen = {
                let entry = self.repo_generation.entry(account.clone()).or_insert(0);
                *entry = entry.wrapping_add(1);
                *entry
            };
            let clients = self.clients.clone();
            let start_rev_gen = clients.revocation_generation();
            let start_acct_gen = cache
                .as_ref()
                .map(|c| c.account_generation(&account.key(), account.username()));
            let client = clients.for_account(account.clone());
            let repo_key = format!("org-repos:{}", account.key());
            let cache_clone = cache.clone();
            let acct_for_cb = account.clone();
            let rx = Runtime::global(cx).spawn(async move {
                data::load_with_cache(client, Route::Repositories, None, force, days, None).await
            });
            cx.spawn(async move |this, cx| {
                let Ok(outcome) = rx.await else {
                    let _ = this.update(cx, |this, cx| {
                        if this.config_generation == config_gen
                            && this.repo_generation.get(&acct_for_cb).copied() == Some(repo_gen)
                        {
                            this.in_flight_repos.remove(&acct_for_cb);
                            cx.emit(GitHubPrefetchEvent::Updated);
                        }
                    });
                    return;
                };
                let _ = this.update(cx, |this, cx| {
                    if this.config_generation != config_gen
                        || this.repo_generation.get(&acct_for_cb).copied() != Some(repo_gen)
                    {
                        return;
                    }
                    this.in_flight_repos.remove(&acct_for_cb);
                    let err_revoked = matches!(
                        outcome,
                        Err(GitHubError::Authentication
                            | GitHubError::Denied
                            | GitHubError::CliUnavailable
                            | GitHubError::NotFound)
                    );
                    if err_revoked || this.clients.is_revoked_since(&acct_for_cb, start_rev_gen) {
                        if matches!(outcome, Err(GitHubError::NotFound)) {
                            this.clients
                                .for_account(acct_for_cb.clone())
                                .invalidate_memory();
                        }
                        if let Some(cache) = &cache_clone
                            && (!this.clients.has_data_cache()
                                || matches!(outcome, Err(GitHubError::NotFound)))
                        {
                            let write = cache.invalidate_account(&acct_for_cb.key());
                            crate::data_cache::persist(write, cx);
                        }
                        if let Err(err) = &outcome {
                            this.repo_errors
                                .insert(acct_for_cb.clone(), err.to_string());
                        }
                        this.purge_account_revocation(&acct_for_cb, cx);
                        return;
                    }
                    match outcome {
                        Ok((_, Some(cached))) => {
                            let completed_ms = now_epoch_ms();
                            if let (Some(cache), Some(expected_acct_gen)) =
                                (&cache_clone, start_acct_gen)
                            {
                                let buddy_core::data_cache::PutOutcome::Stored(write) = cache
                                    .put_for_account(
                                        &acct_for_cb.key(),
                                        acct_for_cb.username(),
                                        expected_acct_gen,
                                        repo_key,
                                        &cached,
                                        completed_ms,
                                    )
                                else {
                                    cx.emit(GitHubPrefetchEvent::Updated);
                                    return;
                                };
                                crate::data_cache::persist(write.map(|w| *w), cx);
                            }
                            this.repo_errors.remove(&acct_for_cb);
                            let seq = this.repo_commit_seq.entry(acct_for_cb.clone()).or_insert(0);
                            *seq = seq.wrapping_add(1);
                            this.org_repos_fetched_at.insert(acct_for_cb, completed_ms);
                        }
                        Ok((_, None)) => {
                            this.repo_errors.remove(&acct_for_cb);
                        }
                        Err(err) => {
                            this.repo_errors.insert(acct_for_cb, err.to_string());
                        }
                    }
                    cx.emit(GitHubPrefetchEvent::Updated);
                });
            })
            .detach();
        }
    }

    fn purge_after_revocation(&mut self, cx: &mut Context<Self>) {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.modes.clear();
        self.seen.clear();
        self.unseen_urls.clear();
        self.pending_seen_marks.clear();
        self.skipped_startup_modes.clear();
        self.in_flight_modes.clear();
        self.mode_generation.clear();
        self.in_flight_repos.clear();
        self.repo_generation.clear();
        self.org_repos_fetched_at.clear();
        self.active_prs_total = None;
        cx.emit(GitHubPrefetchEvent::Revoked);
    }

    /// Retain healthy accounts' partial PR snapshot when another configured
    /// account was revoked, without aborting healthy accounts' org-repo prefetches.
    fn apply_partial_revocation(
        &mut self,
        mode: PrMode,
        healthy_snapshot: ModeSnapshot,
        revoked: &[AccountScope],
        cx: &mut Context<Self>,
    ) {
        for acct in revoked {
            self.org_repos_fetched_at.remove(acct);
            self.modes
                .retain(|_, snapshot| !snapshot.source_accounts.contains(acct));
        }
        self.seen.clear();
        self.unseen_urls.clear();
        self.pending_seen_marks.clear();
        self.active_prs_total = None;
        self.active_prs_error = Some(
            "Active PR total unavailable: a GitHub account lost access. Retry or open Settings."
                .into(),
        );
        self.modes.insert(mode, healthy_snapshot);
        cx.emit(GitHubPrefetchEvent::Revoked);
    }

    /// Purge cached data potentially containing a revoked account's private rows
    /// while preserving post-revocation healthy-only snapshots and other healthy
    /// accounts' org-repo loads.
    fn purge_account_revocation(&mut self, revoked: &AccountScope, cx: &mut Context<Self>) {
        self.org_repos_fetched_at.remove(revoked);
        self.modes
            .retain(|_, snapshot| !snapshot.source_accounts.contains(revoked));
        self.seen.clear();
        self.unseen_urls.clear();
        self.pending_seen_marks.clear();
        self.active_prs_total = None;
        cx.emit(GitHubPrefetchEvent::Revoked);
    }

    fn apply_mode_snapshot(
        &mut self,
        mode: PrMode,
        snapshot: ModeSnapshot,
        clear_gen: Option<u64>,
        cx: &mut Context<Self>,
    ) {
        self.skipped_startup_modes.remove(&mode);
        self.mode_errors.remove(&mode);
        let urls = snapshot.urls.clone();
        let fetched_at_ms = snapshot.fetched_at_ms;
        let complete = snapshot.complete;
        self.modes.insert(mode, snapshot);
        if is_tracked_mode(mode) && complete {
            let pending_mark = self.pending_seen_marks.remove(&mode);
            let needs_seed = !self.seen.contains_key(&mode);
            if pending_mark || needs_seed {
                self.persist_seen_set(mode, &urls, fetched_at_ms, clear_gen, cx);
            }
        }
        self.recompute_unseen();
        self.recompute_active_prs_total(clear_gen, cx);
        cx.emit(GitHubPrefetchEvent::Updated);
    }

    fn persist_seen_set(
        &mut self,
        mode: PrMode,
        urls: &[String],
        now_ms: i64,
        clear_gen: Option<u64>,
        cx: &App,
    ) -> bool {
        let Some((accounts, _)) = &self.inputs else {
            return false;
        };
        if accounts.is_empty() {
            return false;
        }
        if let Some(cache) = self.current_cache(cx) {
            let target_gen = clear_gen.unwrap_or_else(|| cache.clear_generation());
            if cache.clear_generation() != target_gen {
                return false;
            }
            let seen_key = seen_prs_cache_key(&account_keys(accounts), mode.key());
            let write = cache.put(target_gen, seen_key, &urls, now_ms);
            if (cache.is_persistent() && write.is_none()) || cache.clear_generation() != target_gen
            {
                return false;
            }
            crate::data_cache::persist(write, cx);
        }
        self.seen
            .insert(mode, urls.iter().cloned().collect::<HashSet<_>>());
        true
    }

    fn recompute_active_prs_total(&mut self, clear_gen: Option<u64>, cx: &App) {
        if !self.in_flight_modes.is_empty() || !self.foreground_modes.is_empty() {
            return;
        }
        if let Some(error) = self.mode_errors.values().next().cloned() {
            self.active_prs_error = Some(error);
            return;
        }
        let required_gen =
            clear_gen.or_else(|| self.current_cache(cx).map(|cache| cache.clear_generation()));
        if let Some(total) = self.derived_complete_total(required_gen) {
            self.active_prs_total = Some(total);
            self.active_prs_error = None;
            self.active_prs_refreshed = Some(Instant::now());
            if let Some((accounts, days)) = &self.inputs
                && !accounts.is_empty()
                && let Some(cache) = self.current_cache(cx)
            {
                let target_gen = required_gen.unwrap_or_else(|| cache.clear_generation());
                if cache.clear_generation() == target_gen {
                    let key = dashboard_active_prs_key(accounts, *days);
                    let write =
                        cache.put(target_gen, key, &CachedActivePrs { total }, now_epoch_ms());
                    crate::data_cache::persist(write, cx);
                }
            }
        } else if self.modes.values().any(|snapshot| !snapshot.complete) {
            self.active_prs_error = Some(
                "Active PR total unavailable: a GitHub list is incomplete. Retry or open the PR lists."
                    .into(),
            );
        }
    }

    /// Purge cached snapshots, unseen sets, and active-PR totals after a
    /// foreground authentication or access revocation error.
    pub(crate) fn record_revocation(&mut self, cx: &mut Context<Self>) {
        self.config_generation = self.config_generation.wrapping_add(1);
        self.modes.clear();
        self.seen.clear();
        self.unseen_urls.clear();
        self.pending_seen_marks.clear();
        self.in_flight_modes.clear();
        self.foreground_modes.clear();
        self.skipped_startup_modes.clear();
        self.mode_generation.clear();
        self.in_flight_repos.clear();
        self.foreground_repos.clear();
        self.repo_generation.clear();
        self.org_repos_fetched_at.clear();
        self.active_prs_total = None;
        cx.emit(GitHubPrefetchEvent::Updated);
    }

    /// Mark a PR mode as actively loading in `GitHubView`, superseding any
    /// older in-flight background prefetch and suppressing duplicates until completion.
    pub(crate) fn begin_foreground_pulls(&mut self, mode: PrMode) {
        let entry = self.mode_generation.entry(mode).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.in_flight_modes.remove(&mode);
        self.foreground_modes.insert(mode);
    }

    pub(crate) fn end_foreground_pulls(&mut self, mode: PrMode) {
        self.foreground_modes.remove(&mode);
    }

    /// Release a cancelled foreground PR load and backfill the mode if startup
    /// prefetch skipped it while it was running.
    pub(crate) fn cancel_foreground_pulls(&mut self, mode: PrMode, cx: &mut Context<Self>) {
        self.foreground_modes.remove(&mode);
        if !self.skipped_startup_modes.remove(&mode) {
            return;
        }
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.foreground_modes.contains(&mode) {
                    this.skipped_startup_modes.insert(mode);
                    return;
                }
                if !this.modes.contains_key(&mode)
                    && !this.in_flight_modes.contains(&mode)
                    && !this.mode_errors.contains_key(&mode)
                {
                    this.initial_prefetch_done = false;
                    this.prefetch_if_stale(false, false, cx);
                }
            });
        });
    }

    pub(crate) fn record_foreground_pull_error(
        &mut self,
        mode: PrMode,
        error: String,
        cx: &mut Context<Self>,
    ) {
        self.foreground_modes.remove(&mode);
        self.skipped_startup_modes.remove(&mode);
        self.mode_errors.insert(mode, error);
        self.recompute_active_prs_total(None, cx);
        cx.emit(GitHubPrefetchEvent::Updated);
    }

    /// Mark an account's org repositories as actively loading in `GitHubView`,
    /// superseding any older in-flight background prefetch and suppressing duplicates.
    pub(crate) fn begin_foreground_repos(&mut self, account: &AccountScope) {
        let entry = self.repo_generation.entry(account.clone()).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.in_flight_repos.remove(account);
        self.foreground_repos.insert(account.clone());
    }

    pub(crate) fn end_foreground_repos(&mut self, account: &AccountScope) {
        self.foreground_repos.remove(account);
    }

    pub(crate) fn is_background_mode_in_flight(&self, mode: PrMode) -> bool {
        self.in_flight_modes.contains(&mode)
    }

    pub(crate) fn is_background_repo_in_flight(&self, account: &AccountScope) -> bool {
        self.in_flight_repos.contains(account)
    }

    pub(crate) fn mode_error(&self, mode: PrMode) -> Option<&str> {
        self.mode_errors.get(&mode).map(String::as_str)
    }

    pub(crate) fn repo_error(&self, account: &AccountScope) -> Option<&str> {
        self.repo_errors.get(account).map(String::as_str)
    }

    pub(crate) fn mode_is_complete(&self, mode: PrMode) -> bool {
        self.modes.get(&mode).is_some_and(|m| m.complete)
    }

    pub(crate) fn org_repos_commit_seq(&self, account: &AccountScope) -> u64 {
        self.repo_commit_seq.get(account).copied().unwrap_or(0)
    }

    /// Record a foreground PR list completion from `GitHubView` so sidebar
    /// badges, unseen indicators, and the dashboard active-PR total stay in sync.
    pub(crate) fn record_foreground_pulls(
        &mut self,
        load: ForegroundPullLoad<'_>,
        cx: &mut Context<Self>,
    ) {
        self.foreground_modes.remove(&load.mode);
        self.reconcile(cx);
        if !matches!(
            self.inputs.as_ref(),
            Some((current_accounts, current_days))
                if current_accounts.as_slice() == load.accounts && *current_days == load.days
        ) {
            return;
        }
        if self
            .current_cache(cx)
            .is_some_and(|c| c.clear_generation() != load.clear_gen)
        {
            return;
        }
        let entry = self.mode_generation.entry(load.mode).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.in_flight_modes.remove(&load.mode);
        let urls = canonical_sorted_urls(load.urls);
        self.apply_mode_snapshot(
            load.mode,
            ModeSnapshot {
                count: load.count,
                urls,
                fetched_at_ms: now_epoch_ms(),
                complete: load.complete,
                clear_gen: load.clear_gen,
                source_accounts: load.accounts.iter().cloned().collect(),
            },
            Some(load.clear_gen),
            cx,
        );
    }

    /// Record a foreground repositories list load from `GitHubView` so
    /// background prefetch skips re-fetching fresh org repositories.
    pub(crate) fn record_foreground_repos(
        &mut self,
        account: &AccountScope,
        clear_gen: u64,
        cx: &App,
    ) {
        self.foreground_repos.remove(account);
        self.reconcile(cx);
        if self
            .current_cache(cx)
            .is_some_and(|c| c.clear_generation() != clear_gen)
        {
            return;
        }
        let entry = self.repo_generation.entry(account.clone()).or_insert(0);
        *entry = entry.wrapping_add(1);
        self.in_flight_repos.remove(account);
        self.repo_errors.remove(account);
        self.org_repos_fetched_at
            .insert(account.clone(), now_epoch_ms());
    }

    /// Mark a tracked PR mode (`MyPrs` or `NeedsReview`) as seen on an explicit
    /// user open. Returns the set of PR URLs that were unseen immediately prior
    /// to marking, so the opened view can display a "New" indicator on them.
    ///
    /// Never call from tab or history restoration.
    pub(crate) fn mark_as_seen(&mut self, mode: PrMode, cx: &mut Context<Self>) -> HashSet<String> {
        self.reconcile(cx);
        if !is_tracked_mode(mode) {
            return HashSet::new();
        }
        let previously_unseen = self.unseen_urls.get(&mode).cloned().unwrap_or_default();
        if let Some(snapshot) = self.modes.get(&mode).cloned()
            && snapshot.complete
        {
            if self.persist_seen_set(
                mode,
                &snapshot.urls,
                now_epoch_ms(),
                Some(snapshot.clear_gen),
                cx,
            ) {
                self.pending_seen_marks.remove(&mode);
                self.recompute_unseen();
                cx.emit(GitHubPrefetchEvent::Updated);
            } else {
                // Another process cleared/evicted the cache or a write invalidated
                // this snapshot's generation: clear stale in-memory state, re-hydrate
                // any surviving persisted entries (preserving `seen-prs:` for other
                // modes after ordinary writes), queue mark-as-seen, and notify views.
                self.clients.clear();
                self.modes.clear();
                self.seen.clear();
                self.unseen_urls.clear();
                self.active_prs_total = None;
                self.hydrate_current(cx);
                self.pending_seen_marks.insert(mode);
                cx.emit(GitHubPrefetchEvent::Revoked);
            }
        } else {
            self.pending_seen_marks.insert(mode);
        }
        previously_unseen
    }

    pub(crate) fn mode_badge(&self, mode: PrMode) -> Option<ModeBadgeInfo> {
        let snapshot = self.modes.get(&mode)?;
        let unseen = self.unseen_urls.get(&mode).map(HashSet::len).unwrap_or(0);
        Some(ModeBadgeInfo {
            count: snapshot.count,
            unseen,
            fetched_at_ms: snapshot.fetched_at_ms,
        })
    }

    pub(crate) fn is_unseen(&self, mode: PrMode, url: &str) -> bool {
        self.unseen_urls
            .get(&mode)
            .is_some_and(|urls| urls.contains(url))
    }

    pub(crate) fn active_prs_total(&self) -> Option<u64> {
        self.active_prs_total
    }

    pub(crate) fn active_prs_error(&self) -> Option<&str> {
        self.active_prs_error.as_deref()
    }

    pub(crate) fn active_prs_loading(&self) -> bool {
        !self.in_flight_modes.is_empty() || !self.foreground_modes.is_empty()
    }

    pub(crate) fn sync_status(&self, cx: &App, now: Instant) -> SyncStatus {
        let config = &Settings::global(cx).config;
        if config.github.accounts.is_empty() {
            return SyncStatus::Hidden;
        }
        if !self.in_flight_modes.is_empty() || !self.foreground_modes.is_empty() {
            return SyncStatus::Syncing;
        }
        let next = config
            .pr
            .auto_refresh
            .then_some(self.active_prs_attempted)
            .flatten()
            .map(|at| (at + interval_duration(&config.pr)).saturating_duration_since(now));
        SyncStatus::Idle {
            next,
            last: self
                .active_prs_refreshed
                .map(|at| now.saturating_duration_since(at)),
            auto_refresh: config.pr.auto_refresh,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::config::{AppConfig, GitHubAccount};
    use buddy_core::github::{ApiRequest, ApiResponse, Transport};
    use gpui_kit::AppContext as _;
    use std::collections::BTreeMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn config_with_accounts(accounts: &[(&str, &str)], auto_refresh: bool) -> AppConfig {
        let mut config = AppConfig::default();
        config.github.accounts = accounts
            .iter()
            .map(|(username, org)| GitHubAccount {
                username: (*username).into(),
                org: (*org).into(),
                repo_root: None,
                usage_provider: None,
                extra: Default::default(),
            })
            .collect();
        config.pr.auto_refresh = auto_refresh;
        config.pr.refresh_interval = 15.0;
        config.pr.recently_merged_days = 7.0;
        config
    }

    struct PrefetchFixture {
        pr_numbers: Mutex<Vec<u64>>,
        fail_auth: std::sync::atomic::AtomicBool,
        fail_query_substr: Mutex<Option<String>>,
        truncated: std::sync::atomic::AtomicBool,
        total_calls: AtomicUsize,
        search_calls: AtomicUsize,
        repo_calls: AtomicUsize,
    }

    impl PrefetchFixture {
        fn new(numbers: Vec<u64>) -> Self {
            Self {
                pr_numbers: Mutex::new(numbers),
                fail_auth: std::sync::atomic::AtomicBool::new(false),
                fail_query_substr: Mutex::new(None),
                truncated: std::sync::atomic::AtomicBool::new(false),
                total_calls: AtomicUsize::new(0),
                search_calls: AtomicUsize::new(0),
                repo_calls: AtomicUsize::new(0),
            }
        }
    }

    impl Transport for PrefetchFixture {
        fn request<'a>(
            &'a self,
            _account: &'a AccountScope,
            request: ApiRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
        > {
            Box::pin(async move {
                self.total_calls.fetch_add(1, Ordering::SeqCst);
                if self.fail_auth.load(Ordering::SeqCst) {
                    return Err(GitHubError::Authentication);
                }
                if request.path.starts_with("/users/") {
                    return Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::json!({"type": "Organization"}),
                    });
                }
                if request.path.contains("/repos") {
                    self.repo_calls.fetch_add(1, Ordering::SeqCst);
                    return Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::json!([{
                            "name": "demo",
                            "full_name": "team/demo",
                            "private": true,
                            "archived": false,
                            "fork": false,
                            "html_url": "https://github.com/team/demo",
                            "default_branch": "main",
                            "stargazers_count": 3,
                            "forks_count": 1,
                            "open_issues_count": 2,
                            "size": 128,
                            "updated_at": "2026-10-15T12:00:00Z"
                        }]),
                    });
                }
                self.search_calls.fetch_add(1, Ordering::SeqCst);
                if let Some(substr) = self.fail_query_substr.lock().unwrap().clone()
                    && request
                        .body
                        .as_ref()
                        .is_some_and(|b| b.to_string().contains(&substr))
                {
                    return Err(GitHubError::Network);
                }
                let numbers = self.pr_numbers.lock().unwrap().clone();
                let nodes: Vec<_> = numbers
                    .iter()
                    .map(|&n| {
                        serde_json::json!({
                            "number": n,
                            "title": format!("PR #{n}"),
                            "state": "OPEN",
                            "createdAt": "2026-10-15T12:00:00Z",
                            "updatedAt": format!("2026-10-15T12:0{n}:00Z"),
                            "mergedAt": "2026-10-15T12:00:00Z",
                            "headRefName": "feature",
                            "baseRefName": "main",
                            "headRefOid": "1111111111111111111111111111111111111111",
                            "changedFiles": 1,
                            "isDraft": false,
                            "reviewDecision": "REVIEW_REQUIRED",
                            "author": {"login": "alice"},
                            "repository": {"nameWithOwner": "team/demo", "databaseId": 100 + n},
                            "latestOpinion": {"nodes": []},
                            "reviewThreads": {"totalCount": 0}
                        })
                    })
                    .collect();
                let truncated = self.truncated.load(Ordering::SeqCst);
                Ok(ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "search": {
                                "issueCount": if truncated { 1001 } else { nodes.len() },
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": nodes
                            }
                        }
                    }),
                })
            })
        }
    }

    #[gpui_kit::test]
    fn startup_prefetch_seeds_seen_state_detects_new_prs_and_marks_as_seen(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            // Initial prefetch runs even when auto_refresh is false.
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                false,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let state = prefetch.read(cx);
            // First launch seeds seen-prs:* so unseen count is 0.
            let my_prs = state.mode_badge(PrMode::MyPrs).expect("my-prs prefetched");
            assert_eq!(my_prs.count, 1);
            assert_eq!(my_prs.unseen, 0);
            assert!(state.mode_badge(PrMode::NeedsReview).is_some());
            assert!(state.mode_badge(PrMode::NeedANudge).is_some());
            assert!(state.mode_badge(PrMode::RecentlyMerged).is_some());
            assert!(state.active_prs_total().is_some());
            // Org repos were also prefetched into DataCache.
            assert_eq!(fixture.repo_calls.load(Ordering::SeqCst), 1);
            assert!(
                cache
                    .get::<CachedGitHubRoute>("org-repos:team/alice", now_epoch_ms())
                    .is_some()
            );
        });

        // A second non-forced prefetch while data is still fresh does zero fetches.
        let calls_before = fixture.search_calls.load(Ordering::SeqCst);
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.prefetch_if_stale(false, true, cx));
        });
        cx.run_until_parked();
        assert_eq!(fixture.search_calls.load(Ordering::SeqCst), calls_before);

        // Now PR #2 arrives on a forced refresh -> unseen count becomes 1!
        *fixture.pr_numbers.lock().unwrap() = vec![1, 2];
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();

        let unseen = cx.update(|cx| {
            let state = prefetch.read(cx);
            let badge = state.mode_badge(PrMode::MyPrs).unwrap();
            assert_eq!(badge.count, 2);
            assert_eq!(badge.unseen, 1);
            assert!(state.is_unseen(PrMode::MyPrs, "https://github.com/team/demo/pull/2"));
            assert!(!state.is_unseen(PrMode::MyPrs, "https://github.com/team/demo/pull/1"));
            prefetch.update(cx, |this, cx| this.mark_as_seen(PrMode::MyPrs, cx))
        });
        assert!(unseen.contains("https://github.com/team/demo/pull/2"));
        assert_eq!(unseen.len(), 1);
        cx.update(|cx| {
            assert_eq!(
                prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().unseen,
                0
            );
        });
    }

    #[gpui_kit::test]
    fn early_mark_as_seen_and_truncated_results_respect_seeding_rules(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        fixture.truncated.store(true, Ordering::SeqCst);
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            // Queue an explicit open before any data has arrived.
            entity.update(cx, |this, cx| {
                assert!(this.mark_as_seen(PrMode::NeedsReview, cx).is_empty());
                this.refresh(false, cx);
            });
            entity
        });
        cx.run_until_parked();

        // Truncated results must neither seed seen-prs:* nor produce a bogus total.
        cx.update(|cx| {
            let state = prefetch.read(cx);
            assert!(state.active_prs_total().is_none());
            assert!(state.active_prs_error().is_some());
            assert!(state.seen.is_empty());
            assert!(state.pending_seen_marks.contains(&PrMode::NeedsReview));
        });

        // Once a complete result arrives, the pending mark applies immediately.
        fixture.truncated.store(false, Ordering::SeqCst);
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let state = prefetch.read(cx);
            assert!(state.pending_seen_marks.is_empty());
            assert!(state.seen.contains_key(&PrMode::NeedsReview));
            assert_eq!(state.mode_badge(PrMode::NeedsReview).unwrap().unseen, 0);
            assert!(state.active_prs_total().is_some());
        });
    }

    #[gpui_kit::test]
    fn clear_and_revocation_drop_badges_seen_state_and_totals(cx: &mut gpui_kit::TestAppContext) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(prefetch.read(cx).active_prs_total().is_some());
        });

        // Auth failure revokes caches and clears private badges/totals.
        fixture.fail_auth.store(true, Ordering::SeqCst);
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let state = prefetch.read(cx);
            assert!(state.mode_badge(PrMode::MyPrs).is_none());
            assert!(state.active_prs_total().is_none());
            assert!(state.seen.is_empty());
        });

        // Clear resets everything cleanly.
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.clear(cx));
            let state = prefetch.read(cx);
            assert!(state.mode_badge(PrMode::MyPrs).is_none());
            assert!(state.pending_seen_marks.is_empty());
        });
    }

    #[gpui_kit::test]
    fn failed_refresh_preserves_last_verified_total_without_fabricating_hybrid(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        let initial_total = cx.update(|cx| prefetch.read(cx).active_prs_total().unwrap());
        assert!(initial_total > 0);

        // Increase PR count to 2, but make RecentlyMerged (`is:merged`) fail with a transient error.
        *fixture.pr_numbers.lock().unwrap() = vec![1, 2];
        *fixture.fail_query_substr.lock().unwrap() = Some("is:merged".into());
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let state = prefetch.read(cx);
            assert_eq!(
                state.active_prs_total(),
                Some(initial_total),
                "partial failure must retain last verified total instead of combining stale + fresh counts"
            );
            assert!(
                state.active_prs_error().is_some(),
                "failed mode must surface an active PR refresh error"
            );
        });
    }

    #[gpui_kit::test]
    fn clear_during_inflight_prefetch_discards_stale_snapshot_and_derived_writes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        struct GatedFixture {
            gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
            started_tx: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
        }

        impl Transport for GatedFixture {
            fn request<'a>(
                &'a self,
                _account: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
            > {
                Box::pin(async move {
                    if request.path.starts_with("/users/") {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!({"type": "Organization"}),
                        });
                    }
                    if let Some(tx) = self.started_tx.lock().unwrap().take() {
                        let _ = tx.send(());
                    }
                    let rx = self.gate.lock().unwrap().take();
                    if let Some(rx) = rx {
                        let _ = rx.await;
                    }
                    if request.path.contains("/repos") {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!([]),
                        });
                    }
                    Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::json!({
                            "data": {
                                "search": {
                                    "issueCount": 1,
                                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                                    "nodes": [{
                                        "number": 9,
                                        "title": "Stale pre-clear PR",
                                        "state": "OPEN",
                                        "createdAt": "2026-10-15T12:00:00Z",
                                        "updatedAt": "2026-10-15T12:09:00Z",
                                        "mergedAt": "2026-10-15T12:00:00Z",
                                        "headRefName": "feature",
                                        "baseRefName": "main",
                                        "headRefOid": "1111111111111111111111111111111111111111",
                                        "changedFiles": 1,
                                        "isDraft": false,
                                        "reviewDecision": "REVIEW_REQUIRED",
                                        "author": {"login": "alice"},
                                        "repository": {"nameWithOwner": "team/demo", "databaseId": 109},
                                        "latestOpinion": {"nodes": []},
                                        "reviewThreads": {"totalCount": 0}
                                    }]
                                }
                            }
                        }),
                    })
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let (gate_tx, gate_rx) = futures::channel::oneshot::channel();
        let (started_tx, started_rx) = futures::channel::oneshot::channel();
        let fixture = Arc::new(GatedFixture {
            gate: Mutex::new(Some(gate_rx)),
            started_tx: Mutex::new(Some(started_tx)),
        });
        let clients = GitHubClients::with_transport(fixture).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.foreground_executor()
            .clone()
            .block_test(started_rx)
            .unwrap();

        // Advance DataCache clear generation while requests are still in flight,
        // without calling prefetch.clear(), verifying clear_gen guard directly.
        cache.clear().unwrap();
        let _ = gate_tx.send(());
        cx.run_until_parked();

        cx.update(|cx| {
            let state = prefetch.read(cx);
            assert!(
                state.mode_badge(PrMode::MyPrs).is_none(),
                "stale pre-clear prefetch must not populate in-memory mode snapshot"
            );
            assert!(state.seen.is_empty());
            assert!(state.active_prs_total().is_none());
            let seen_key = seen_prs_cache_key(&["team/alice".into()], PrMode::MyPrs.key());
            assert!(
                cache
                    .get::<Vec<String>>(&seen_key, now_epoch_ms())
                    .is_none()
            );
        });
    }

    #[gpui_kit::test]
    fn cross_process_eviction_blocks_mark_as_seen_from_restoring_private_urls(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(buddy_core::data_cache::FILE_NAME);
        let cache_b = Arc::new(DataCache::open(Some(path.clone()), now_epoch_ms()));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        let clients =
            GitHubClients::with_transport(fixture.clone()).with_data_cache(cache_b.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache_b.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        // A second PR arrives so MyPrs has a complete snapshot with an unseen URL.
        *fixture.pr_numbers.lock().unwrap() = vec![1, 2];
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();

        // Another Buddy process revokes team/alice on the shared disk cache.
        let cache_a = DataCache::open(Some(path.clone()), now_epoch_ms());
        cache_a.invalidate_account_sync("team/alice");

        // Opening MyPrs in Process B must NOT restore private PR URLs to disk.
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| {
                let _ = this.mark_as_seen(PrMode::MyPrs, cx);
            });
            let state = prefetch.read(cx);
            assert!(
                state.mode_badge(PrMode::MyPrs).is_none(),
                "stale snapshot invalidated across processes must be dropped"
            );
            assert!(state.pending_seen_marks.contains(&PrMode::MyPrs));
        });
        let reopened = DataCache::open(Some(path), now_epoch_ms());
        let seen_key = seen_prs_cache_key(&["team/alice".into()], PrMode::MyPrs.key());
        assert!(
            reopened
                .get::<Vec<String>>(&seen_key, now_epoch_ms())
                .is_none(),
            "revoked private URLs must not be restored to disk after cross-process eviction"
        );
    }

    #[gpui_kit::test]
    fn incomplete_prefetch_respects_refresh_interval_instead_of_retrying_every_poll(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        fixture.truncated.store(true, Ordering::SeqCst);
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        let calls_after_initial = fixture.search_calls.load(Ordering::SeqCst);
        assert!(calls_after_initial > 0);

        // Periodic 30-second poll within refresh_interval must NOT re-query capped modes.
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.prefetch_if_stale(false, true, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            fixture.search_calls.load(Ordering::SeqCst),
            calls_after_initial,
            "capped/incomplete searches must wait for refresh_interval instead of hammering on every 30s poll"
        );

        // Manual forced refresh still retries immediately.
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();
        assert!(fixture.search_calls.load(Ordering::SeqCst) > calls_after_initial);
    }

    #[gpui_kit::test]
    fn partial_revocation_preserves_healthy_accounts_badge(cx: &mut gpui_kit::TestAppContext) {
        struct PartialRevokeFixture;

        impl Transport for PartialRevokeFixture {
            fn request<'a>(
                &'a self,
                account: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
            > {
                Box::pin(async move {
                    if account.username() == "alice" {
                        return Err(GitHubError::Authentication);
                    }
                    if request.path.starts_with("/users/") {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!({"type": "Organization"}),
                        });
                    }
                    if request.path.contains("/repos") {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!([]),
                        });
                    }
                    Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::json!({
                            "data": {
                                "search": {
                                    "issueCount": 1,
                                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                                    "nodes": [{
                                        "number": 42,
                                        "title": "Healthy Bob PR",
                                        "state": "OPEN",
                                        "createdAt": "2026-10-15T12:00:00Z",
                                        "updatedAt": "2026-10-15T12:42:00Z",
                                        "mergedAt": "2026-10-15T12:00:00Z",
                                        "headRefName": "feature",
                                        "baseRefName": "main",
                                        "headRefOid": "1111111111111111111111111111111111111111",
                                        "changedFiles": 1,
                                        "isDraft": false,
                                        "reviewDecision": "REVIEW_REQUIRED",
                                        "author": {"login": "bob"},
                                        "repository": {"nameWithOwner": "team-b/demo", "databaseId": 142},
                                        "latestOpinion": {"nodes": []},
                                        "reviewThreads": {"totalCount": 0}
                                    }]
                                }
                            }
                        }),
                    })
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let clients = GitHubClients::with_transport(Arc::new(PartialRevokeFixture))
            .with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team-a"), ("bob", "team-b")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let state = prefetch.read(cx);
            let badge = state
                .mode_badge(PrMode::MyPrs)
                .expect("healthy account PR count must remain available on partial revocation");
            assert_eq!(badge.count, 1);
            assert_eq!(badge.unseen, 0);
            assert!(state.active_prs_total().is_none());
            assert!(state.seen.is_empty());
            assert!(
                cache
                    .get::<CachedGitHubRoute>("org-repos:team-b/bob", now_epoch_ms())
                    .is_some(),
                "healthy account's org-repo prefetch must still warm cache when another account fails auth"
            );
        });
    }

    #[gpui_kit::test]
    fn single_list_refresh_after_write_does_not_persist_stale_hybrid_dashboard_total(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(buddy_core::data_cache::FILE_NAME);
        let cache = Arc::new(DataCache::open(Some(path.clone()), now_epoch_ms()));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        let initial_total = cx.update(|cx| prefetch.read(cx).active_prs_total().unwrap());

        // Simulate an ordinary GitHub write (e.g. approving a PR) invalidating cached lists/total.
        cache.invalidate_account_data_sync("team/alice");
        let post_write_gen = cache.clear_generation();
        let active_key =
            dashboard_active_prs_key(&[AccountScope::new("alice", "team").unwrap()], 7);
        assert!(
            cache
                .get::<CachedActivePrs>(&active_key, now_epoch_ms())
                .is_none()
        );

        // Refreshing only MyPrs must NOT combine it with pre-write NeedsReview/NeedANudge/RecentlyMerged.
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| {
                this.record_foreground_pulls(
                    ForegroundPullLoad {
                        accounts: &[AccountScope::new("alice", "team").unwrap()],
                        days: 7,
                        mode: PrMode::MyPrs,
                        count: 2,
                        urls: vec![
                            "https://github.com/team/demo/pull/1".into(),
                            "https://github.com/team/demo/pull/2".into(),
                        ],
                        complete: true,
                        clear_gen: post_write_gen,
                    },
                    cx,
                );
            });
            assert_eq!(
                prefetch.read(cx).active_prs_total(),
                Some(initial_total),
                "single-list refresh must not fabricate a fresh total from invalidated peer lists"
            );
        });
        assert!(
            cache
                .get::<CachedActivePrs>(&active_key, now_epoch_ms())
                .is_none(),
            "stale hybrid total must not be persisted to DataCache"
        );
    }

    #[gpui_kit::test]
    fn memory_only_cache_publishes_prefetch_badges_totals_and_mark_as_seen(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let cache = Arc::new(DataCache::open(None, now_epoch_ms()));
        assert!(!cache.is_persistent());
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let state = prefetch.read(cx);
            assert_eq!(state.mode_badge(PrMode::MyPrs).unwrap().count, 1);
            assert_eq!(state.mode_badge(PrMode::MyPrs).unwrap().unseen, 0);
            assert!(state.active_prs_total().is_some());
            assert!(
                cache
                    .get::<CachedGitHubRoute>("org-repos:team/alice", now_epoch_ms())
                    .is_some()
            );
        });

        // A second PR arrives; unseen badge appears and mark_as_seen clears it.
        *fixture.pr_numbers.lock().unwrap() = vec![1, 2];
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.refresh(true, cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().unseen,
                1
            );
            let unseen = prefetch.update(cx, |this, cx| this.mark_as_seen(PrMode::MyPrs, cx));
            assert_eq!(unseen.len(), 1);
            assert_eq!(
                prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().unseen,
                0
            );
        });
    }

    #[gpui_kit::test]
    fn persistent_auth_failure_respects_refresh_interval_on_periodic_poll(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Arc::new(DataCache::open(
            Some(dir.path().join(buddy_core::data_cache::FILE_NAME)),
            now_epoch_ms(),
        ));
        let fixture = Arc::new(PrefetchFixture::new(vec![1]));
        fixture.fail_auth.store(true, Ordering::SeqCst);
        let clients = GitHubClients::with_transport(fixture.clone()).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                true,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        let total_after_fail = fixture.total_calls.load(Ordering::SeqCst);
        assert!(
            total_after_fail > 0,
            "initial prefetch must have attempted GitHub requests"
        );

        // Next 30-second periodic poll while still inside refresh_interval must not retry.
        cx.update(|cx| {
            prefetch.update(cx, |this, cx| this.prefetch_if_stale(false, true, cx));
        });
        cx.run_until_parked();
        assert_eq!(
            fixture.total_calls.load(Ordering::SeqCst),
            total_after_fail,
            "persistent auth failures must respect refresh_interval on 30s polls"
        );
    }

    #[gpui_kit::test]
    fn ordinary_local_write_preserves_badges_and_totals_with_auto_refresh_off(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(buddy_core::data_cache::FILE_NAME);
        let cache = Arc::new(DataCache::open(Some(path.clone()), now_epoch_ms()));
        let other_process = DataCache::open(Some(path), now_epoch_ms());
        let fixture = Arc::new(PrefetchFixture::new(vec![1, 2]));
        let clients = GitHubClients::with_transport(fixture).with_data_cache(cache.clone());
        let revoked_events = Arc::new(AtomicUsize::new(0));

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                false,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            let counter = revoked_events.clone();
            cx.subscribe(&entity, move |_, event, _| {
                if matches!(event, GitHubPrefetchEvent::Revoked) {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
            })
            .detach();
            entity.update(cx, |this, cx| this.refresh(false, cx));
            entity
        });
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(prefetch.read(cx).active_prs_total(), Some(6));
            assert_eq!(
                prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().count,
                2
            );
            // Simulate an ordinary local GitHub write (e.g. posting a PR comment).
            cache.invalidate_account_data_sync("team/alice");
            prefetch.update(cx, |this, cx| this.sync_cross_process_epoch(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(
                revoked_events.load(Ordering::SeqCst),
                0,
                "ordinary local write must not emit Revoked"
            );
            assert_eq!(
                prefetch.read(cx).active_prs_total(),
                Some(6),
                "ordinary local write must preserve dashboard active-PR total"
            );
            assert_eq!(
                prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().count,
                2,
                "ordinary local write must preserve PR sidebar badges"
            );

            // A cross-process revocation MUST still purge and emit Revoked.
            other_process.invalidate_account_sync("team/alice");
            prefetch.update(cx, |this, cx| this.sync_cross_process_epoch(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(revoked_events.load(Ordering::SeqCst), 1);
            assert_eq!(prefetch.read(cx).active_prs_total(), None);
            assert!(prefetch.read(cx).mode_badge(PrMode::MyPrs).is_none());
        });
    }

    #[gpui_kit::test]
    fn cancelled_startup_foreground_load_backfills_missing_mode_with_auto_refresh_off(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let cache = Arc::new(DataCache::in_memory());
        let fixture = Arc::new(PrefetchFixture::new(vec![1, 2]));
        let clients = GitHubClients::with_transport(fixture).with_data_cache(cache.clone());

        let prefetch = cx.update(|cx| {
            cx.set_global(Settings::new(config_with_accounts(
                &[("alice", "team")],
                false,
            )));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let entity = cx.new(|cx| {
                GitHubPrefetch::with_test_deps(clients.clone(), Some(cache.clone()), false, cx)
            });
            entity.update(cx, |this, cx| {
                // Simulate GitHubView starting a foreground MyPrs load before startup prefetch runs.
                this.begin_foreground_pulls(PrMode::MyPrs);
                this.prefetch_if_stale(false, false, cx);
            });
            entity
        });
        cx.run_until_parked();

        cx.update(|cx| {
            // Startup finished the other three modes, skipping MyPrs.
            assert!(prefetch.read(cx).mode_badge(PrMode::MyPrs).is_none());
            assert_eq!(
                prefetch
                    .read(cx)
                    .mode_badge(PrMode::NeedsReview)
                    .unwrap()
                    .count,
                2
            );
            assert_eq!(prefetch.read(cx).active_prs_total(), None);

            // User navigates away before foreground MyPrs returns.
            prefetch.update(cx, |this, cx| {
                this.cancel_foreground_pulls(PrMode::MyPrs, cx)
            });
        });
        cx.run_until_parked();

        cx.update(|cx| {
            assert_eq!(
                prefetch.read(cx).mode_badge(PrMode::MyPrs).unwrap().count,
                2,
                "cancelling a foreground load skipped by startup prefetch must backfill MyPrs"
            );
            assert_eq!(
                prefetch.read(cx).active_prs_total(),
                Some(6),
                "backfilling the cancelled startup mode must complete the dashboard total"
            );
        });
    }
}
