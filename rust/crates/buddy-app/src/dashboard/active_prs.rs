//! Electron sums the four list badge counts, not unique open PRs.
use std::collections::HashSet;
use std::time::{Duration, Instant};

use buddy_core::config::{GitHubConfig, PrConfig};
use buddy_core::data_cache::CachedActivePrs;
use buddy_core::github::{AccountScope, GitHubClients, PrMode};
use gpui_kit::Context;

use super::DashboardView;
use crate::settings::Settings;

pub(super) fn cache_key(github: &GitHubConfig, pr: &PrConfig) -> String {
    let mut scopes: Vec<String> = github
        .accounts
        .iter()
        .filter_map(|account| AccountScope::from_account(account).ok().map(|s| s.key()))
        .collect();
    scopes.sort();
    scopes.dedup();
    let days = pr.recently_merged_days.clamp(1.0, 3650.0) as u32;
    format!("dashboard:active-prs:{}:d{days}", scopes.join(","))
}

#[derive(Default)]
pub(super) struct ActivePrs {
    pub total: Option<u64>,
    pub error: Option<String>,
    pub loading: bool,
    inputs: Option<(GitHubConfig, PrConfig)>,
    attempted: Option<Instant>,
    /// The last time a refresh produced a total.
    refreshed: Option<Instant>,
    generation: u64,
}

/// The status bar's background sync item (`BackgroundSyncStatus` in
/// `StatusBar.tsx`). The native app's background GitHub sync is this
/// refresh of the four PR lists behind the PR total.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SyncStatus {
    /// No GitHub account is configured, so nothing syncs.
    Hidden,
    Syncing,
    Idle {
        /// Time until the next automatic refresh; `None` when none is due
        /// (automatic refresh is off, or nothing has been attempted yet).
        next: Option<Duration>,
        last: Option<Duration>,
        auto_refresh: bool,
    },
}

impl SyncStatus {
    pub(crate) fn label(&self) -> Option<String> {
        match self {
            Self::Hidden => None,
            Self::Syncing => Some("Syncing PR lists…".to_string()),
            Self::Idle {
                next: Some(next), ..
            } => Some(format!("Next sync {}", countdown(*next))),
            Self::Idle {
                auto_refresh: true, ..
            } => Some("Auto-refresh active".to_string()),
            Self::Idle { .. } => Some("Auto-refresh off".to_string()),
        }
    }

    pub(crate) fn tooltip(&self) -> String {
        match self {
            Self::Hidden => String::new(),
            Self::Syncing => "Syncing the four PR lists for every configured account".to_string(),
            Self::Idle { next, last, .. } => format!(
                "Last updated {} · Next refresh in {}",
                last.map(|ago| buddy_core::format::ago(ago.as_millis() as u64))
                    .unwrap_or_else(|| "never".to_string()),
                next.map(countdown).unwrap_or_else(|| "—".to_string())
            ),
        }
    }
}

/// `formatSecondsCountdown`: `now` once the refresh is due.
fn countdown(remaining: Duration) -> String {
    if remaining.is_zero() {
        "now".to_string()
    } else {
        buddy_core::format::countdown(remaining.as_millis() as u64)
    }
}

/// The automatic refresh interval: `pr.refreshInterval` minutes, at least one
/// minute and at most one day.
fn interval(pr: &PrConfig) -> Duration {
    let seconds = if pr.refresh_interval.is_finite() {
        (pr.refresh_interval * 60.0).clamp(60.0, 86400.0)
    } else {
        900.0
    };
    Duration::from_secs_f64(seconds)
}

impl ActivePrs {
    pub(super) fn seed_cached(
        &mut self,
        github: &GitHubConfig,
        pr: &PrConfig,
        total: u64,
        age: Duration,
    ) {
        self.inputs = Some((github.clone(), pr.clone()));
        self.total = Some(total);
        self.error = None;
        self.refreshed = Instant::now().checked_sub(age);
    }

    pub(super) fn clear(&mut self) {
        *self = Self {
            generation: self.generation + 1,
            ..Default::default()
        };
    }

    fn begin(&mut self, github: &GitHubConfig, pr: &PrConfig, force: bool) -> Option<u64> {
        let changed = self
            .inputs
            .as_ref()
            .is_none_or(|old| old != &(github.clone(), pr.clone()));
        if changed {
            // The last successful refresh belonged to the previous accounts.
            self.total = None;
            self.error = None;
            self.refreshed = None;
        }
        let needs_initial = self.attempted.is_none();
        let due = pr.auto_refresh
            && self
                .attempted
                .is_some_and(|at| at.elapsed() >= interval(pr));
        if !changed && (self.loading || (!force && !due && !needs_initial)) {
            return None;
        }
        self.inputs = Some((github.clone(), pr.clone()));
        self.attempted = Some(Instant::now());
        self.loading = true;
        self.generation += 1;
        Some(self.generation)
    }

    fn complete(&mut self, generation: u64, result: Result<u64, String>) {
        if generation != self.generation {
            return;
        }
        self.loading = false;
        match result {
            Ok(total) => {
                self.total = Some(total);
                self.error = None;
                self.refreshed = Some(Instant::now());
            }
            Err(error) => self.error = Some(error),
        }
    }
}

impl ActivePrs {
    pub(crate) fn sync_status(
        &self,
        github: &GitHubConfig,
        pr: &PrConfig,
        now: Instant,
    ) -> SyncStatus {
        if github.accounts.is_empty() {
            return SyncStatus::Hidden;
        }
        if self.loading {
            return SyncStatus::Syncing;
        }
        let next = pr
            .auto_refresh
            .then_some(self.attempted)
            .flatten()
            .map(|at| (at + interval(pr)).saturating_duration_since(now));
        SyncStatus::Idle {
            next,
            last: self.refreshed.map(|at| now.saturating_duration_since(at)),
            auto_refresh: pr.auto_refresh,
        }
    }
}

impl DashboardView {
    pub(super) fn restore_cached_active_prs(&mut self, cx: &gpui_kit::App) {
        let Some(cache) = crate::data_cache::cache(cx) else {
            return;
        };
        let config = &Settings::global(cx).config;
        if config.github.accounts.is_empty() {
            return;
        }
        let key = cache_key(&config.github, &config.pr);
        let now_ms = jiff::Timestamp::now().as_millisecond();
        let Some(cached) = cache.get::<CachedActivePrs>(&key, now_ms) else {
            return;
        };
        let age = Duration::from_millis(now_ms.saturating_sub(cached.fetched_at_ms).unsigned_abs());
        self.active_prs
            .seed_cached(&config.github, &config.pr, cached.data.total, age);
    }

    pub(super) fn refresh_active_prs(&mut self, force: bool, cx: &mut Context<Self>) {
        if let Some(prefetch) = &self.github_prefetch {
            prefetch.update(cx, |prefetch, cx| prefetch.refresh(force, cx));
            return;
        }
        // The shell also consumes this total while the dashboard is hidden.
        if !cx.has_global::<crate::runtime::Runtime>() {
            return;
        }
        let config = &Settings::global(cx).config;
        let github = config.github.clone();
        let pr = config.pr.clone();
        let Some(generation) = self.active_prs.begin(&github, &pr, force) else {
            return;
        };
        let cache = (!github.accounts.is_empty())
            .then(|| crate::data_cache::cache(cx))
            .flatten();
        let clear_gen = cache.as_ref().map(|c| c.clear_generation()).unwrap_or(0);
        let key = cache_key(&github, &pr);
        let clients = crate::data_cache::github_clients(cx);
        self.run(cx, count(clients, github, pr), move |this, result, cx| {
            let total = result.as_ref().ok().copied();
            this.active_prs.complete(generation, result);
            if generation == this.active_prs.generation
                && let Some(total) = total
                && let Some(cache) = cache
            {
                let now_ms = jiff::Timestamp::now().as_millisecond();
                let write = cache.put(clear_gen, key, &CachedActivePrs { total }, now_ms);
                crate::data_cache::persist(write, cx);
            }
        });
    }
}

async fn count(clients: GitHubClients, github: GitHubConfig, pr: PrConfig) -> Result<u64, String> {
    let mut accounts = HashSet::new();
    for account in github.accounts {
        accounts
            .insert(AccountScope::new(&account.username, &account.org).map_err(|e| e.to_string())?);
    }
    let mut total = 0;
    for mode in PrMode::ALL {
        let mut pulls = HashSet::new();
        for account in &accounts {
            let result = clients
                .for_account(account.clone())
                .pull_requests(
                    mode,
                    pr.recently_merged_days.clamp(1.0, 3650.0) as u32,
                    false,
                )
                .await
                .map_err(|e| e.to_string())?;
            // A partial list cannot establish a total. Keep any previous total
            // with a visible error rather than presenting an undercount as exact.
            if result.truncated || !result.warnings.is_empty() {
                return Err("Active PR total unavailable: a GitHub list is incomplete. Retry or open the PR lists.".into());
            }
            pulls.extend(result.items.into_iter().map(|pull| pull.target));
        }
        total += pulls.len() as u64;
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::config::GitHubAccount;

    struct Fixture {
        incomplete: bool,
        fail: bool,
    }
    impl buddy_core::github::Transport for Fixture {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            request: buddy_core::github::ApiRequest,
        ) -> std::pin::Pin<
            Box<
                dyn std::future::Future<
                        Output = Result<
                            buddy_core::github::ApiResponse,
                            buddy_core::github::GitHubError,
                        >,
                    > + Send
                    + 'a,
            >,
        > {
            Box::pin(async move {
                assert!(!request.is_write);
                if self.fail {
                    return Err(buddy_core::github::GitHubError::Network);
                }
                let body = if request.path.starts_with("/users/") {
                    serde_json::json!({"type":"Organization"})
                } else {
                    serde_json::json!({"data":{"search":{
                        "issueCount":if self.incomplete {1001} else {1},
                        "pageInfo":{"hasNextPage":false,"endCursor":null},
                        "nodes":[{"number":1,"title":"Shared PR","state":"OPEN","createdAt":"2026-10-29","updatedAt":"2026-10-29",
                            "headRefName":"work","baseRefName":"main","headRefOid":"abc","changedFiles":1,"isDraft":false,
                            "author":{"login":"author"},"repository":{"nameWithOwner":"team/repo"},
                            "latestOpinion":{"nodes":[{"state":"APPROVED"}]},"reviewThreads":{"totalCount":0}}]
                    }}})
                };
                Ok(buddy_core::github::ApiResponse {
                    status: 200,
                    headers: Default::default(),
                    body,
                })
            })
        }
    }
    fn accounts() -> GitHubConfig {
        serde_json::from_value(serde_json::json!({"accounts":[
            {"username":"first","org":"team"},{"username":"second","org":"team"},
            {"username":"FIRST","org":"TEAM"}
        ]}))
        .unwrap()
    }
    #[tokio::test]
    async fn totals_dedupe_across_accounts_but_sum_overlapping_modes() {
        let clients = GitHubClients::with_transport(std::sync::Arc::new(Fixture {
            incomplete: false,
            fail: false,
        }));
        // Same PR in authored, merged and nudge; approved PR is excluded from Needs Review.
        assert_eq!(
            count(clients, accounts(), PrConfig::default())
                .await
                .unwrap(),
            3
        );
        assert_eq!(
            count(
                GitHubClients::default(),
                GitHubConfig::default(),
                PrConfig::default()
            )
            .await
            .unwrap(),
            0
        );
    }
    #[tokio::test]
    async fn failed_or_incomplete_lists_never_become_zero_totals() {
        for fixture in [
            Fixture {
                incomplete: true,
                fail: false,
            },
            Fixture {
                incomplete: false,
                fail: true,
            },
        ] {
            assert!(
                count(
                    GitHubClients::with_transport(std::sync::Arc::new(fixture)),
                    accounts(),
                    PrConfig::default()
                )
                .await
                .is_err()
            );
        }
    }

    #[test]
    fn clearing_cache_rejects_inflight_result_even_after_reload() {
        let mut state = ActivePrs::default();
        let github = GitHubConfig::default();
        let pr = PrConfig::default();
        let old = state.begin(&github, &pr, false).unwrap();
        state.clear();
        let new = state.begin(&github, &pr, false).unwrap();
        state.complete(old, Ok(99));
        assert!(state.loading);
        assert_eq!(state.total, None);
        state.complete(new, Ok(0));
        assert_eq!(state.total, Some(0));
    }

    #[test]
    fn refresh_retains_last_total_on_failure_and_recovers() {
        let mut state = ActivePrs::default();
        let github = GitHubConfig::default();
        let pr = PrConfig::default();
        let first = state.begin(&github, &pr, false).unwrap();
        assert!(state.begin(&github, &pr, true).is_none());
        state.complete(first, Ok(12));
        assert!(state.begin(&github, &pr, false).is_none());
        let retry = state.begin(&github, &pr, true).unwrap();
        state.complete(retry, Err("offline".into()));
        assert_eq!(state.total, Some(12));
        assert_eq!(state.error.as_deref(), Some("offline"));
        let retry = state.begin(&github, &pr, true).unwrap();
        state.complete(retry, Ok(0));
        assert_eq!(state.total, Some(0));
        assert!(state.error.is_none());
    }

    #[test]
    fn account_change_clears_total_and_rejects_old_response() {
        let mut state = ActivePrs::default();
        let mut github = GitHubConfig::default();
        let pr = PrConfig::default();
        let old = state.begin(&github, &pr, false).unwrap();
        state.complete(old, Ok(8));
        assert!(state.refreshed.is_some());
        github.accounts.push(GitHubAccount {
            username: "second".into(),
            org: "team".into(),
            repo_root: None,
            usage_provider: None,
            extra: Default::default(),
        });
        let new = state.begin(&github, &pr, false).unwrap();
        assert_eq!(state.total, None);
        assert_eq!(
            state.refreshed, None,
            "a new scope has not been refreshed yet"
        );
        state.complete(old, Ok(99));
        assert_eq!(state.total, None);
        assert!(state.loading);
        state.complete(new, Ok(3));
        assert_eq!(state.total, Some(3));
    }

    fn one_account() -> GitHubConfig {
        serde_json::from_value(serde_json::json!({"accounts":[{"username":"first","org":"team"}]}))
            .unwrap()
    }

    #[test]
    fn sync_status_follows_the_refresh_cycle() {
        let mut state = ActivePrs::default();
        let github = one_account();
        let pr = PrConfig {
            refresh_interval: 5.0,
            auto_refresh: true,
            ..Default::default()
        };
        let now = Instant::now();
        assert_eq!(
            state.sync_status(&GitHubConfig::default(), &pr, now),
            SyncStatus::Hidden
        );
        let idle = state.sync_status(&github, &pr, now);
        assert_eq!(idle.label().as_deref(), Some("Auto-refresh active"));
        assert_eq!(idle.tooltip(), "Last updated never · Next refresh in —");

        let generation = state.begin(&github, &pr, false).unwrap();
        let syncing = state.sync_status(&github, &pr, Instant::now());
        assert_eq!(syncing, SyncStatus::Syncing);
        assert_eq!(syncing.label().as_deref(), Some("Syncing PR lists…"));

        state.complete(generation, Ok(3));
        let attempted = state.attempted.unwrap();
        let later = attempted + Duration::from_secs(48);
        state.refreshed = Some(attempted);
        let idle = state.sync_status(&github, &pr, later);
        assert_eq!(idle.label().as_deref(), Some("Next sync 4m 12s"));
        assert_eq!(
            idle.tooltip(),
            "Last updated just now · Next refresh in 4m 12s"
        );

        let overdue = state.sync_status(&github, &pr, attempted + Duration::from_secs(400));
        assert_eq!(overdue.label().as_deref(), Some("Next sync now"));
        assert_eq!(
            overdue.tooltip(),
            "Last updated 6m ago · Next refresh in now"
        );
    }

    #[test]
    fn sync_status_without_automatic_refresh_has_no_countdown() {
        let mut state = ActivePrs::default();
        let github = one_account();
        let pr = PrConfig {
            auto_refresh: false,
            ..Default::default()
        };
        let generation = state.begin(&github, &pr, false).unwrap();
        state.complete(generation, Err("offline".into()));
        let idle = state.sync_status(&github, &pr, Instant::now());
        assert_eq!(idle.label().as_deref(), Some("Auto-refresh off"));
        assert_eq!(idle.tooltip(), "Last updated never · Next refresh in —");
    }

    #[test]
    fn automatic_refresh_respects_off_and_retries_after_interval() {
        let mut state = ActivePrs::default();
        let github = GitHubConfig::default();
        let mut pr = PrConfig {
            auto_refresh: false,
            ..Default::default()
        };
        let generation = state.begin(&github, &pr, false).unwrap();
        state.complete(generation, Ok(2));
        state.attempted = Some(Instant::now() - Duration::from_secs(3600));
        assert!(state.begin(&github, &pr, false).is_none());
        pr.auto_refresh = true;
        let generation = state.begin(&github, &pr, false).unwrap();
        state.complete(generation, Ok(4));
        state.attempted = Some(Instant::now() - Duration::from_secs(3600));
        assert!(state.begin(&github, &pr, false).is_some());
    }

    #[test]
    fn seeded_cache_preserves_total_and_age_while_initial_refresh_runs() {
        let mut state = ActivePrs::default();
        let github = one_account();
        let pr = PrConfig::default();
        state.seed_cached(&github, &pr, 7, Duration::from_secs(120));
        assert_eq!(state.total, Some(7));
        assert!(state.refreshed.is_some());
        assert!(state.attempted.is_none());

        // Initial refresh runs without wiping the seeded total on screen.
        let generation = state.begin(&github, &pr, false).expect("initial refresh");
        assert_eq!(state.total, Some(7));
        assert!(state.loading);

        // Once live refresh finishes, the new total replaces the seeded value.
        state.complete(generation, Ok(9));
        assert_eq!(state.total, Some(9));
        assert!(!state.loading);
    }
}
