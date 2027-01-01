//! Native GitHub workspace. Reads cancel on navigation; writes retain their receipt.
mod address_comments;
#[cfg(test)]
mod address_fixture;
mod ai_reviews;
mod avatars;
mod controls;
pub(crate) mod data;
mod issue_actions;
mod list_actions;
mod nudges;
mod org_user;
mod pr_detail;
mod quota;
mod reviews;
#[cfg(test)]
mod tests;
mod workbench;

use buddy_core::github::{
    self, AccountScope, GitHubClients, GitHubError, PageCursor, PendingWrite, PrMode, PullRef,
    SelectionState, ViewMode, WriteAction,
};
use futures::future::{AbortHandle, Abortable};
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    Styled, Window, div,
};
use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use crate::runtime::Runtime;
use crate::settings::Settings;
use crate::zoom::zpx;
use buddy_core::stats::github_activity::GitHubOpen;
use data::{PageData, PullTab, RepoTab, Route, UserTab};

/// The key of a PR's write lock: one per account and PR, shared by the PR
/// page and the PR list rows.
fn write_lock_key(account: &AccountScope, pull: &PullRef) -> String {
    format!("{}:{}", account.key(), pull.key())
}

/// Update a loaded comment's reaction groups in place after a confirmed write.
fn toggle_reaction_groups(
    groups: &mut Vec<github::ReactionGroup>,
    reaction: github::Reaction,
    remove: bool,
) {
    let key = reaction.graphql();
    if let Some(group) = groups.iter_mut().find(|g| g.content == key) {
        if remove {
            if group.viewer_has_reacted {
                group.count = group.count.saturating_sub(1);
                group.viewer_has_reacted = false;
            }
        } else if !group.viewer_has_reacted {
            group.count = group.count.saturating_add(1);
            group.viewer_has_reacted = true;
        }
    } else if !remove {
        groups.push(github::ReactionGroup {
            content: key.to_string(),
            count: 1,
            viewer_has_reacted: true,
        });
    }
}

fn format_filter_badge_label(active_filter: &str) -> String {
    const MAX_PREVIEW_CHARS: usize = 24;
    if active_filter.trim().is_empty() {
        return "Filtered: (whitespace)".to_string();
    }
    let char_count = active_filter.chars().count();
    if char_count > MAX_PREVIEW_CHARS {
        let preview: String = active_filter.chars().take(MAX_PREVIEW_CHARS).collect();
        format!("Filtered: {preview:?}…")
    } else {
        format!("Filtered: {active_filter:?}")
    }
}

fn open_activity_for_account(
    from_account: Option<&AccountScope>,
    from: &Route,
    to_account: Option<&AccountScope>,
    to: &Route,
) -> Option<GitHubOpen> {
    // Switching organizations while already on Repositories expands a different
    // organization's repository list in Electron and records reposBrowsed.
    if matches!(to, Route::Repositories) && from_account != to_account {
        return Some(GitHubOpen::RepositoryList);
    }
    open_activity(from, to)
}

/// Electron counts every `openTab` call, including a repeated one. PR lists
/// record their own combined increment through `open_pr_list`.
fn open_activity(from: &Route, to: &Route) -> Option<GitHubOpen> {
    match to {
        Route::Pulls(_) => None,
        // Electron expands the organization's repositories in its sidebar.
        // Choosing the list again while it is shown is not a new expansion.
        Route::Repositories => (from != to).then_some(GitHubOpen::RepositoryList),
        // Electron's People, Teams and team rows are sidebar groups it only
        // expands, and its PR review threads are shown inside the PR page.
        Route::Members | Route::Teams | Route::Team(_) | Route::Thread(_) => None,
        // Electron shows a user on one page; these tabs are its sections.
        Route::User(login, _) if matches!(from, Route::User(current, _) if current.eq_ignore_ascii_case(login)) => {
            None
        }
        Route::Organization
        | Route::Repository(..)
        | Route::Pull(..)
        | Route::Issue(..)
        | Route::Commit(..)
        | Route::User(..) => Some(GitHubOpen::View),
    }
}

/// Electron's `ui.showBookmarkedOnly` applies to the organization's
/// repository list. `None` bookmarks have not loaded or failed to load.
#[derive(Clone, Copy)]
enum RepositoryFilter<'a> {
    All,
    Bookmarked(Option<&'a [github::backend::Bookmark]>),
}

/// The rows a page lists: the text filter, then, with the bookmarked-only
/// filter on, the repositories that have a repository bookmark, as Electron's
/// `filterTreeRepos` does. Rows that are not repositories are not filtered.
fn visible_rows(rows: &[data::Row], query: &str, filter: RepositoryFilter) -> Vec<usize> {
    rows.iter()
        .enumerate()
        .filter(|(_, row)| {
            query.is_empty()
                || format!(
                    "{} {} {} {}",
                    row.title,
                    row.detail,
                    row.body.as_deref().unwrap_or(""),
                    row.labels
                        .iter()
                        .map(|label| label.name.as_str())
                        .collect::<Vec<_>>()
                        .join(" ")
                )
                .to_lowercase()
                .contains(query)
        })
        .filter(|(_, row)| match (filter, &row.route) {
            (RepositoryFilter::Bookmarked(bookmarks), Some(Route::Repository(repo, _))) => {
                bookmarks.is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item.target().ok().as_ref() == Some(repo))
                })
            }
            _ => true,
        })
        .map(|(index, _)| index)
        .collect()
}

pub enum GitHubEvent {
    PrepareAssistantReview(github::GitHubClient, github::PullRef),
    /// Open the assistant and send it a prompt, as Electron's
    /// `assistant:send-prompt` event does.
    SendAssistantPrompt(crate::copilot_view::chat::AssistantPrompt),
    /// Open the Ralph form for a pull request or issue, as Electron's handoffs do.
    StartRalph(crate::ralph_view::Handoff),
    /// Electron's Re-review: prepare the PR's review with Electron's prompt
    /// scoped to the commits after the last reviewed head.
    PrepareAssistantReReview {
        client: github::GitHubClient,
        pull: github::PullRef,
        /// The newest run's reviewed head, if it recorded one.
        reviewed_head: Option<String>,
    },
    /// Electron's `copilot:open-result`: show a saved review result. With
    /// `publish`, the PR its run was listed under, the publication
    /// confirmation is prepared once it loads, if the result is for that PR.
    OpenSavedResult {
        id: String,
        publish: Option<github::PullRef>,
    },
}
impl gpui_kit::EventEmitter<GitHubEvent> for GitHubView {}
impl GitHubView {
    pub(crate) fn show_status_prs(&mut self, cx: &mut Context<Self>) {
        self.open_pr_list(PrMode::MyPrs, cx);
    }
    pub(crate) fn terminal_context(
        &self,
        cx: &App,
    ) -> Option<buddy_core::terminal_panel::PanelTab> {
        let repo = match &self.route {
            Route::Repository(repo, _) | Route::Issue(repo, _) | Route::Commit(repo, _) => repo,
            Route::Pull(pull, _) => &pull.repository,
            Route::Thread(thread) => &thread.0.pull().repository,
            _ => return None,
        };
        let slug = repo.full_name();
        let (owner, name) = slug.split_once('/')?;
        Some(buddy_core::terminal_panel::PanelTab {
            title: name.into(),
            cwd: self
                .local_repository(owner, name, cx)
                .map(|path| path.to_string_lossy().into_owned())
                .unwrap_or_default(),
            repo_slug: Some(slug),
            color: None,
        })
    }

    /// The account this view shows, so a Ralph loop started from it works as that account.
    fn ralph_account(&self) -> Option<String> {
        self.account
            .as_ref()
            .map(|account| account.username().to_owned())
    }

    fn local_repository(&self, owner: &str, name: &str, cx: &App) -> Option<std::path::PathBuf> {
        crate::ralph_view::local_repository(
            &Settings::global(cx).config.github.accounts,
            owner,
            name,
            self.account.as_ref().map(|account| account.username()),
        )
    }
}
pub struct GitHubView {
    clients: GitHubClients,
    account: Option<AccountScope>,
    configured_accounts: Vec<AccountScope>,
    route: Route,
    history: Vec<(Option<AccountScope>, Route)>,
    pub(crate) shell_navigation: bool,
    show_list_tools: bool,
    prefetch: Option<Entity<crate::github_prefetch::GitHubPrefetch>>,
    coalesced_route: Option<Route>,
    coalesced_repo_commit_seq: Option<u64>,
    foreground_sync: Option<ForegroundSync>,
    active_unseen: Option<(PrMode, HashSet<String>)>,
    mode_badges: BTreeMap<String, (usize, Instant)>,
    selection: SelectionState,
    read_abort: Option<AbortHandle>,
    data: Option<PageData>,
    /// True when `data` was hydrated synchronously from the native disk cache
    /// and a live background refresh has not yet replaced it.
    data_from_disk_cache: bool,
    loading: bool,
    active: bool,
    error: Option<String>,
    status: Option<String>,
    filter: Entity<InputState>,
    draft: Entity<TextareaState>,
    clear_inputs: bool,
    clear_draft: Option<String>,
    pending: Option<PendingWrite>,
    /// Set when `pending` was prepared from a PR list row.
    pending_list: Option<list_actions::ListOrigin>,
    /// The latest write started from each PR list row, per account and PR.
    row_writes: BTreeMap<String, list_actions::RowWrite>,
    /// The row whose unresolved review threads are being read for the
    /// assistant, from its menu's Address Unresolved Comments.
    addressing: Option<list_actions::RowTarget>,
    /// The payload last handed to the assistant, until it says what it did.
    handoff: Option<list_actions::Handoff>,
    /// J4: the current Address Unresolved Comments click's generation.
    address_generation: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Start Ralph Loop…'s read of an issue from a list row, and how many
    /// such reads have started (each read's id).
    issue_read: Option<issue_actions::IssueRead>,
    issue_reads: u64,
    write_busy: bool,
    must_reload: bool,
    view_mode: ViewMode,
    sync_generation: u64,
    seen_revocation_generation: u64,
    backend_warning: Option<String>,
    write_locks: BTreeMap<String, Route>,
    bookmarks: Option<Vec<github::backend::Bookmark>>,
    nudge_email: Entity<InputState>,
    pending_nudge: Option<github::nudge::PreparedNudge>,
    unknown_nudges: HashSet<String>,
    nudge_editing: bool,
    merged_days: u32,
    review_watches: BTreeMap<(String, github::ReviewKind), github::ReviewWatch>,
    review_status: BTreeMap<(String, github::ReviewKind), String>,
    review_abort: Option<AbortHandle>,
    review_poll_at: Option<Instant>,
    review_loading: bool,
    review_sound: crate::notification_audio::SoundPreview,
    overview: workbench::OverviewExtras,
    /// Per GitHub login, for the life of the view: see [`quota`].
    quota: quota::QuotaTracker,
    /// Where a PR's saved AI review runs are read.
    reviews: std::sync::Arc<dyn ai_reviews::Source>,
    /// The shown PR's review state, shared by its AI Reviews tab and its
    /// Conversation banner (R1), read after the page.
    review_state: Option<ai_reviews::Slot>,
    /// Advanced whenever the shown account, route or page read changes; a
    /// banner read begun under another generation is not shown.
    review_generation: u64,
    review_read_abort: Option<AbortHandle>,
    /// B2: where the last truncated banner read stopped, for its account and
    /// PR, so Retry and Refresh continue past it. Kept across invalidation.
    review_resume: Option<(String, ai_reviews::Resume)>,
    /// Cached exact-case `owner/repo` spellings observed from loaded GitHub
    /// payloads so empty repository subtabs and commits/issues tabs preserve
    /// Electron-compatible bookmark and view-mode keys.
    repo_display_names: BTreeMap<github::RepositoryRef, String>,
    conversation_filter: pr_detail::ConversationFilter,
    show_resolved_threads: bool,
    collapsed_files: HashSet<String>,
    conversation_more_loading: bool,
    conversation_generation: u64,
    /// Inline thread reply target and composer state on `PullTab::Conversation`.
    reply_target: Option<github::ThreadRef>,
    reply_draft: Entity<TextareaState>,
    clear_reply_draft: Option<String>,
    /// Organization member roster filter, sort, and spotlight state (`Route::Organization`).
    org_member_filter: Entity<InputState>,
    org_roster_filter: org_user::RosterFilter,
    org_roster_sort: org_user::RosterSort,
    org_spotlight_member: Option<String>,
    /// Session-scoped safe avatar image cache (falls back to initials badges).
    avatars: avatars::AvatarCache,
    /// Tests: entering the view does not read the Convex preferences, which
    /// need the app's I/O runtime.
    #[cfg(test)]
    skip_preference_sync: bool,
}

struct LoadContext {
    ticket: github::RequestTicket,
    force: bool,
    more: bool,
    write_key: Option<String>,
    can_unlock: bool,
}

#[derive(Clone)]
enum ForegroundSync {
    Pulls(PrMode),
    Repos(AccountScope),
}

impl GitHubView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let merged_days = Settings::global(cx)
            .config
            .pr
            .recently_merged_days
            .clamp(1.0, 3650.0) as u32;
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Title, author, repository, or number")
        });
        let draft = cx.new(|cx| {
            TextareaState::new(window, cx).placeholder("Write a comment or thread reply")
        });
        let reply_draft =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("Write an inline thread reply"));
        let nudge_email = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Author's Slack email; leave empty to use their public GitHub email")
        });
        let org_member_filter =
            cx.new(|cx| InputState::new(window, cx).placeholder("Filter members"));
        for field in [&draft, &reply_draft] {
            cx.subscribe(field, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        for field in [&filter, &nudge_email, &org_member_filter] {
            cx.subscribe(field, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        cx.observe_global::<Settings>(|this, cx| {
            this.reconcile(cx);
            cx.notify();
        })
        .detach();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(5)).await;
                if this
                    .update(cx, |this, cx| {
                        this.configure_refresh(cx);
                        if this.active
                            && !this.loading
                            && !this.write_busy
                            && this.pending.is_none()
                            && this.pending_nudge.is_none()
                            && !this.must_reload
                            && this.selection.refresh_due()
                        {
                            this.load(false, false, cx);
                        }
                        if this.active
                            && !this.loading
                            && !this.write_busy
                            && this.pending.is_none()
                            && this.pending_nudge.is_none()
                        {
                            this.poll_review(cx);
                            this.poll_rate_limit(cx);
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        let configured_accounts = Self::configured_accounts_from_settings(cx);
        Self {
            clients: crate::data_cache::github_clients(cx),
            account: None,
            configured_accounts,
            route: Route::Pulls(PrMode::MyPrs),
            history: Vec::new(),
            shell_navigation: false,
            show_list_tools: false,
            prefetch: None,
            coalesced_route: None,
            coalesced_repo_commit_seq: None,
            foreground_sync: None,
            active_unseen: None,
            mode_badges: BTreeMap::new(),
            selection: SelectionState::default(),
            read_abort: None,
            data: None,
            data_from_disk_cache: false,
            loading: false,
            active: false,
            error: None,
            status: None,
            filter,
            draft,
            clear_inputs: false,
            clear_draft: None,
            pending: None,
            pending_list: None,
            row_writes: BTreeMap::new(),
            addressing: None,
            handoff: None,
            address_generation: Default::default(),
            issue_read: None,
            issue_reads: 0,
            write_busy: false,
            must_reload: false,
            view_mode: ViewMode::Card,
            sync_generation: 0,
            seen_revocation_generation: 0,
            backend_warning: None,
            write_locks: BTreeMap::new(),
            bookmarks: None,
            nudge_email,
            pending_nudge: None,
            unknown_nudges: HashSet::new(),
            nudge_editing: false,
            merged_days,
            review_watches: BTreeMap::new(),
            review_status: BTreeMap::new(),
            review_abort: None,
            review_poll_at: None,
            review_loading: false,
            review_sound: Default::default(),
            overview: Default::default(),
            quota: Default::default(),
            reviews: ai_reviews::source(),
            review_state: None,
            review_generation: 0,
            review_read_abort: None,
            review_resume: None,
            repo_display_names: BTreeMap::new(),
            conversation_filter: pr_detail::ConversationFilter::All,
            show_resolved_threads: true,
            collapsed_files: HashSet::new(),
            conversation_more_loading: false,
            conversation_generation: 0,
            reply_target: None,
            reply_draft,
            clear_reply_draft: None,
            org_member_filter,
            org_roster_filter: org_user::RosterFilter::All,
            org_roster_sort: org_user::RosterSort::NameAsc,
            org_spotlight_member: None,
            avatars: avatars::AvatarCache::default(),
            #[cfg(test)]
            skip_preference_sync: false,
        }
    }

    pub(crate) fn set_prefetch(
        &mut self,
        prefetch: Entity<crate::github_prefetch::GitHubPrefetch>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(
            &prefetch,
            |this, _, event: &crate::github_prefetch::GitHubPrefetchEvent, cx| {
                let revocation_generation = this.clients.revocation_generation();
                if matches!(event, crate::github_prefetch::GitHubPrefetchEvent::Revoked)
                    || revocation_generation != this.seen_revocation_generation
                {
                    this.seen_revocation_generation = revocation_generation;
                    this.cancel_read(cx);
                    this.data = None;
                    this.data_from_disk_cache = false;
                    this.mode_badges.clear();
                    this.active_unseen = None;
                    this.selection.invalidate();
                    if this.active {
                        this.load(true, false, cx);
                    }
                    cx.notify();
                    return;
                }
                this.try_finish_coalesced_load(cx);
                cx.notify();
            },
        )
        .detach();
        self.prefetch = Some(prefetch);
    }

    fn try_finish_coalesced_load(&mut self, cx: &mut Context<Self>) {
        let Some(coalesced) = self.coalesced_route.clone() else {
            return;
        };
        if !self.active || coalesced != self.route {
            self.coalesced_route = None;
            return;
        }
        let Some(prefetch) = self.prefetch.clone() else {
            self.coalesced_route = None;
            return;
        };
        match coalesced {
            Route::Pulls(mode) => {
                if prefetch.read(cx).is_background_mode_in_flight(mode) {
                    return;
                }
                self.coalesced_route = None;
                if let Some(err) = prefetch.read(cx).mode_error(mode).map(str::to_string) {
                    self.loading = false;
                    self.error = Some(err);
                    return;
                }
                self.data = None;
                self.hydrate_from_cache(cx);
                if self.data.is_some() && prefetch.read(cx).mode_is_complete(mode) {
                    self.data_from_disk_cache = false;
                    self.loading = false;
                } else {
                    self.loading = false;
                    self.load(false, false, cx);
                }
            }
            Route::Repositories => {
                let Some(account) = self.account.clone() else {
                    self.coalesced_route = None;
                    self.coalesced_repo_commit_seq = None;
                    self.loading = false;
                    return;
                };
                if prefetch.read(cx).is_background_repo_in_flight(&account) {
                    return;
                }
                self.coalesced_route = None;
                let prev_seq = self.coalesced_repo_commit_seq.take();
                if let Some(err) = prefetch.read(cx).repo_error(&account).map(str::to_string) {
                    self.loading = false;
                    self.error = Some(err);
                    return;
                }
                let committed_fresh = prev_seq
                    .is_some_and(|prev| prefetch.read(cx).org_repos_commit_seq(&account) != prev);
                if committed_fresh {
                    self.data = None;
                    self.hydrate_from_cache_inner(true, cx);
                    if self.data.is_some() {
                        self.data_from_disk_cache = false;
                        self.loading = false;
                        return;
                    }
                }
                self.loading = false;
                self.load(false, false, cx);
            }
            _ => {
                self.coalesced_route = None;
            }
        }
    }

    pub(crate) fn mark_pr_mode_seen(&mut self, mode: PrMode, cx: &mut Context<Self>) {
        if let Some(prefetch) = self.prefetch.clone() {
            let unseen = prefetch.update(cx, |prefetch, cx| prefetch.mark_as_seen(mode, cx));
            self.active_unseen = (!unseen.is_empty()).then_some((mode, unseen));
        } else {
            self.active_unseen = None;
        }
    }

    pub(super) fn is_pull_unseen(&self, url: &str, cx: &App) -> bool {
        let Route::Pulls(mode) = self.route else {
            return false;
        };
        if self
            .active_unseen
            .as_ref()
            .is_some_and(|(active_mode, urls)| *active_mode == mode && urls.contains(url))
        {
            return true;
        }
        self.prefetch
            .as_ref()
            .is_some_and(|prefetch| prefetch.read(cx).is_unseen(mode, url))
    }

    /// Synchronously hydrate `self.data` from the preloaded disk cache so
    /// startup and route navigation show cached rows without a loading flash.
    fn hydrate_from_cache(&mut self, cx: &mut Context<Self>) {
        self.hydrate_from_cache_inner(false, cx);
    }

    fn hydrate_from_cache_inner(&mut self, preserve_live_cursor: bool, cx: &mut Context<Self>) {
        if self.data.is_some() {
            return;
        }
        let accounts = self.pull_list_accounts();
        let Some(cache) = crate::data_cache::cache(cx) else {
            return;
        };
        let now_ms = jiff::Timestamp::now().as_millisecond();
        if let Route::Repository(repo, RepoTab::Overview) = &self.route
            && let Some(account) = &self.account
        {
            let counts_key =
                buddy_core::data_cache::repo_counts_cache_key(&account.key(), &repo.full_name());
            if let Some(cached) =
                cache.get::<buddy_core::data_cache::CachedRepoCounts>(&counts_key, now_ms)
            {
                let mut page = PageData {
                    title: repo.full_name(),
                    repo_counts: Some((repo.clone(), cached.data)),
                    ..Default::default()
                };
                page.rows.push(data::Row::text(
                    "Repository",
                    format!(
                        "{} open issues · {} open PRs",
                        cached
                            .data
                            .open_issues
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "unavailable".into()),
                        cached
                            .data
                            .open_prs
                            .map(|n| n.to_string())
                            .unwrap_or_else(|| "unavailable".into()),
                    ),
                ));
                self.data = Some(page);
                self.data_from_disk_cache = true;
            }
            return;
        }
        let Some(key) = data::route_cache_key_for_accounts(
            self.account.as_ref(),
            &accounts,
            &self.route,
            self.merged_days,
        ) else {
            return;
        };
        let cached = cache.get::<data::CachedRoute>(&key, now_ms).or_else(|| {
            // Preserve offline first-launch hydration across single-account upgrades
            // from the pre-merged `pr:<account>:<mode>:d<days>` cache key.
            if let Route::Pulls(mode) = self.route
                && accounts.len() == 1
            {
                let legacy_key = format!(
                    "pr:{}:{}:d{}",
                    accounts[0].key(),
                    mode.key(),
                    self.merged_days
                );
                cache.get::<data::CachedRoute>(&legacy_key, now_ms)
            } else {
                None
            }
        });
        let Some(cached) = cached else {
            return;
        };
        let age = Duration::from_millis(now_ms.saturating_sub(cached.fetched_at_ms).unsigned_abs());
        let mut page = data::page_from_cached(self.account.as_ref(), cached.data);
        // Never expose a stale pagination cursor on an unverified cached first
        // page; a live first-page refresh or coalesced live prefetch restores Load more.
        if !preserve_live_cursor {
            page.next = None;
        }
        if let Route::Pulls(mode) = self.route {
            let timestamp = Instant::now().checked_sub(age).unwrap_or_else(Instant::now);
            self.mode_badges
                .insert(mode.key().into(), (page.rows.len(), timestamp));
        }
        self.data = Some(page);
        self.data_from_disk_cache = true;
        self.remember_repo_display_names();
        if self.active {
            self.prefetch_visible_avatars(cx);
        }
    }

    pub(super) fn prefetch_visible_avatars(&mut self, cx: &mut Context<Self>) {
        if !cx
            .try_global::<Runtime>()
            .is_some_and(Runtime::has_io_reactor)
        {
            return;
        }
        let Some(data) = &self.data else {
            return;
        };
        let mut urls: Vec<String> = Vec::new();
        for row in &data.rows {
            if let Some(url) = &row.avatar_url {
                urls.push(url.clone());
            } else if let Some(author) = &row.author
                && let Some(url) = github::github_avatar_url_for_login(author)
            {
                urls.push(url);
            }
            if let Some(meta) = &row.pull_meta
                && let Some((org, _)) = meta.repo_display.split_once('/')
                && let Some(url) = github::github_avatar_url_for_login(org)
            {
                urls.push(url);
            }
        }
        if let Some(pull) = &data.pull {
            if let Some(url) = &pull.author_avatar_url {
                urls.push(url.clone());
            } else if let Some(url) = github::github_avatar_url_for_login(&pull.author) {
                urls.push(url);
            }
            for (login, _) in &pull.latest_reviews {
                if let Some(url) = github::github_avatar_url_for_login(login) {
                    urls.push(url);
                }
            }
            for login in &pull.requested_reviewers {
                if let Some(url) = github::github_avatar_url_for_login(login) {
                    urls.push(url);
                }
            }
            for login in &pull.assignees {
                if let Some(url) = github::github_avatar_url_for_login(login) {
                    urls.push(url);
                }
            }
        }
        if let Some(conv) = &data.pr_conversation {
            for comment in &conv.comments {
                if let Some(url) = &comment.author_avatar_url {
                    urls.push(url.clone());
                } else if let Some(url) = github::github_avatar_url_for_login(&comment.author) {
                    urls.push(url);
                }
            }
            for review in &conv.reviews {
                if let Some(url) = &review.author_avatar_url {
                    urls.push(url.clone());
                } else if let Some(url) = github::github_avatar_url_for_login(&review.author) {
                    urls.push(url);
                }
            }
            for thread in &conv.threads {
                for comment in &thread.comments.items {
                    if let Some(url) = &comment.author_avatar_url {
                        urls.push(url.clone());
                    } else if let Some(url) = github::github_avatar_url_for_login(&comment.author) {
                        urls.push(url);
                    }
                }
            }
        }
        if let Some(org_meta) = &data.org_overview {
            for (login, _) in &org_meta.insights.top_contributors {
                if let Some(url) = github::github_avatar_url_for_login(login) {
                    urls.push(url);
                }
            }
            for member in &org_meta.insights.members {
                if let Some(url) = &member.avatar_url {
                    urls.push(url.clone());
                } else if let Some(url) = github::github_avatar_url_for_login(&member.login) {
                    urls.push(url);
                }
            }
        }
        if let Some(user_meta) = &data.user_overview {
            if let Some(url) = &user_meta.avatar_url {
                urls.push(url.clone());
            } else if let Some(url) = github::github_avatar_url_for_login(&user_meta.login) {
                urls.push(url);
            }
        }
        let started = self.avatars.want(urls.iter().map(String::as_str));
        self.spawn_avatar_fetches(started, cx);
    }

    fn spawn_avatar_fetches(&mut self, urls: Vec<String>, cx: &mut Context<Self>) {
        if !cx
            .try_global::<Runtime>()
            .is_some_and(Runtime::has_io_reactor)
        {
            return;
        }
        for url in urls {
            let fetch_url = url.clone();
            let rx = Runtime::global(cx).spawn(async move {
                buddy_core::bookmarks::favicon::fetch_favicon(&fetch_url, None)
                    .await
                    .ok()
            });
            cx.spawn(async move |this, cx| {
                let decoded = rx.await.ok().flatten();
                let _ = this.update(cx, |this, cx| {
                    let next = this.avatars.finished(&url, decoded);
                    this.spawn_avatar_fetches(next, cx);
                    cx.notify();
                });
            })
            .detach();
        }
    }

    fn configured_accounts_from_settings(cx: &App) -> Vec<AccountScope> {
        let mut seen = HashSet::new();
        Settings::global(cx)
            .config
            .github
            .accounts
            .iter()
            .filter_map(|account| AccountScope::from_account(account).ok())
            .filter(|scope| seen.insert(scope.key()))
            .collect()
    }

    fn pull_list_accounts(&self) -> Vec<AccountScope> {
        if !self.configured_accounts.is_empty() {
            self.configured_accounts.clone()
        } else {
            self.account.clone().into_iter().collect()
        }
    }

    pub(super) fn pull_account_available(&self, account: &AccountScope) -> bool {
        if !self.configured_accounts.is_empty() {
            self.configured_accounts.contains(account)
        } else {
            self.account.as_ref() == Some(account)
        }
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let entering = active && !self.active;
        self.active = active;
        if active {
            let revocation_generation = self.clients.revocation_generation();
            let revoked_while_away = revocation_generation != self.seen_revocation_generation;
            if revoked_while_away {
                self.seen_revocation_generation = revocation_generation;
                self.cancel_read(cx);
                self.data = None;
                self.data_from_disk_cache = false;
                self.mode_badges.clear();
                self.active_unseen = None;
                self.selection.invalidate();
            }
            self.reconcile(cx);
            if !revoked_while_away {
                self.hydrate_from_cache(cx);
            }
            if (self.data.is_none() || self.data_from_disk_cache) && !self.loading {
                self.load(revoked_while_away, false, cx);
            }
            if entering {
                self.sync_preferences(cx);
            }
            // B1: retained Conversation data shown again reads its banner.
            self.ensure_reviews(cx);
            self.resume_workbench(cx);
        } else {
            self.invalidate_addressing();
            self.invalidate_reviews();
            self.sync_generation = self.sync_generation.wrapping_add(1);
            self.cancel_read(cx);
            self.selection.invalidate();
            self.pending = None;
            self.pending_list = None;
        }
    }

    pub fn clear_cache(&mut self, cx: &mut Context<Self>) {
        self.clients.clear();
        self.data = None;
        self.data_from_disk_cache = false;
        self.mode_badges.clear();
        self.active_unseen = None;
        self.invalidate_reviews();
        self.invalidate_addressing();
        self.pending = None;
        self.pending_list = None;
        self.selection.invalidate();
        if self.active {
            self.load(true, false, cx);
        }
    }

    fn configure_refresh(&mut self, cx: &App) {
        let pr = &Settings::global(cx).config.pr;
        let seconds = if pr.auto_refresh && pr.refresh_interval.is_finite() {
            (pr.refresh_interval.clamp(1.0, 1440.0) * 60.0) as u64
        } else {
            0
        };
        self.selection
            .set_refresh_interval(Duration::from_secs(seconds));
    }

    fn sync_preferences(&mut self, cx: &mut Context<Self>) {
        #[cfg(test)]
        if self.skip_preference_sync {
            return;
        }
        self.sync_generation = self.sync_generation.wrapping_add(1);
        let generation = self.sync_generation;
        let baseline = Settings::global(cx).config.clone();
        let url = buddy_core::convex_data::convex_url();
        let rx = Runtime::global(cx).spawn(async move {
            futures::join!(
                buddy_core::settings_backend::load(&url),
                github::backend::load_view_modes(&url),
                github::backend::bookmarks(&url)
            )
        });
        cx.spawn(async move |this,cx| {if let Ok((snapshot,modes,bookmarks))=rx.await {this.update(cx,|this,cx| {
            if !this.active || this.sync_generation!=generation {return;}
            match snapshot {
                Ok(snapshot)=>{
                    // Do not overwrite an account or PR preference edited while this read was in flight.
                    let current=&Settings::global(cx).config;
                    if current.github==baseline.github && current.pr==baseline.pr && current.copilot==baseline.copilot {
                        if let Err(error)=Settings::try_update(cx,|config|snapshot.apply_mirror(config)) {this.backend_warning=Some(error.to_string());}
                        else {this.backend_warning=None;}
                    }
                }
                Err(_)=>this.backend_warning=Some("Convex is unavailable. Showing this device's cached accounts and PR preferences; retry by reopening GitHub.".into()),
            }
            if let Ok(modes) = modes {
                Settings::update(cx, |config| {
                    for (key, view) in &modes {
                        if (key.starts_with("pr-list-")
                            || key.starts_with("repo-prs-")
                            || key.starts_with("repo-issues-"))
                            && github::backend::view_mode_for_key(config, key).is_none()
                        {
                            github::backend::set_view_mode_for_key(config, key, *view);
                        }
                    }
                });
            }
            this.bookmarks=bookmarks.ok();
            cx.notify();
        }).ok();}}).detach();
    }

    pub(crate) fn reconcile(&mut self, cx: &mut Context<Self>) {
        let merged_days = Settings::global(cx)
            .config
            .pr
            .recently_merged_days
            .clamp(1.0, 3650.0) as u32;
        let window_changed = self.merged_days != merged_days;
        self.merged_days = merged_days;
        let configured = Self::configured_accounts_from_settings(cx);
        let accounts_changed = self.configured_accounts.len() != configured.len()
            || self
                .configured_accounts
                .iter()
                .zip(&configured)
                .any(|(left, right)| {
                    left.username() != right.username()
                        || left.organization() != right.organization()
                });
        self.configured_accounts = configured;
        let next = self
            .account
            .as_ref()
            .and_then(|current| {
                self.configured_accounts
                    .iter()
                    .find(|account| *account == current)
                    .cloned()
            })
            .or_else(|| self.configured_accounts.first().cloned());
        let account_changed = self
            .account
            .as_ref()
            .map(|a| (a.username(), a.organization()))
            != next.as_ref().map(|a| (a.username(), a.organization()));
        if accounts_changed {
            self.mode_badges.clear();
            self.active_unseen = None;
            self.history.retain(|(acct, route)| {
                matches!(route, Route::Pulls(_))
                    || acct
                        .as_ref()
                        .is_none_or(|a| self.configured_accounts.contains(a))
            });
        }
        if account_changed {
            self.change_account(next, cx);
        } else if accounts_changed && matches!(self.route, Route::Pulls(_)) {
            self.cancel_read(cx);
            self.pending = None;
            self.pending_list = None;
            self.data = None;
            self.data_from_disk_cache = false;
            self.reset_pr_detail_state();
            self.error = None;
            self.invalidate_addressing();
            self.selection.invalidate();
            self.hydrate_from_cache(cx);
            if self.active {
                self.load(false, false, cx);
            }
        }
        if window_changed && self.route == Route::Pulls(PrMode::RecentlyMerged) {
            self.cancel_read(cx);
            self.pending = None;
            self.pending_list = None;
            self.data = None;
            self.data_from_disk_cache = false;
            self.reset_pr_detail_state();
            self.error = None;
            self.invalidate_addressing();
            self.selection.invalidate();
            self.hydrate_from_cache(cx);
            if self.active {
                self.load(false, false, cx);
            }
        }
        self.configure_refresh(cx);
    }

    fn change_account(&mut self, account: Option<AccountScope>, cx: &mut Context<Self>) {
        self.cancel_read(cx);
        self.invalidate_reviews();
        self.account = account;
        self.history.clear();
        self.route = Route::Pulls(PrMode::MyPrs);
        self.active_unseen = None;
        self.data = None;
        self.data_from_disk_cache = false;
        self.reset_pr_detail_state();
        self.org_roster_filter = org_user::RosterFilter::All;
        self.org_spotlight_member = None;
        self.pending = None;
        self.pending_list = None;
        self.status = None;
        self.error = None;
        self.invalidate_addressing();
        self.clear_inputs = true;
        self.update_write_guard();
        self.selection
            .select(self.account.clone(), self.route.key());
        self.hydrate_from_cache(cx);
        if self.active {
            self.load(false, false, cx);
        }
        cx.notify();
    }

    fn cancel_read(&mut self, cx: &mut Context<Self>) {
        self.nudge_editing = false;
        if let Some(abort) = self.review_abort.take() {
            abort.abort();
        }
        self.review_loading = false;
        self.pending_nudge = None;
        if let Some(abort) = self.read_abort.take() {
            abort.abort();
        }
        self.coalesced_route = None;
        self.coalesced_repo_commit_seq = None;
        if let Some(sync) = self.foreground_sync.take()
            && let Some(prefetch) = self.prefetch.clone()
        {
            prefetch.update(cx, |prefetch, cx| match sync {
                ForegroundSync::Pulls(mode) => prefetch.cancel_foreground_pulls(mode, cx),
                ForegroundSync::Repos(account) => prefetch.end_foreground_repos(&account),
            });
        }
        self.loading = false;
    }

    /// A user open request counts even when its list is already selected, as
    /// Electron's openTab callback does. Retained tab restoration uses navigate.
    fn open_pr_list(&mut self, mode: PrMode, cx: &mut Context<Self>) {
        self.open_pr_list_with(mode, cx, Self::record_pr_list_open);
    }

    fn record_pr_list_open(mode: PrMode, cx: &App) {
        let url = buddy_core::convex_data::convex_url();
        Runtime::global(cx).spawn_detached(async move {
            if buddy_core::stats::pr_list_activity::record(&url, mode)
                .await
                .is_err()
            {
                log::debug!("PR-list activity was not confirmed; it will not be replayed");
            }
        });
    }

    fn open_pr_list_with(
        &mut self,
        mode: PrMode,
        cx: &mut Context<Self>,
        record: impl FnOnce(PrMode, &App),
    ) {
        record(mode, cx);
        self.mark_pr_mode_seen(mode, cx);
        self.navigate(Route::Pulls(mode), cx);
    }

    /// A user request for another GitHub view. It records what the Electron
    /// equivalent records, then navigates; restoration and Back use navigate.
    fn open(&mut self, route: Route, cx: &mut Context<Self>) {
        self.open_with(route, cx, Self::record_open);
    }

    fn record_open(open: GitHubOpen, cx: &App) {
        let url = buddy_core::convex_data::convex_url();
        Runtime::global(cx).spawn_detached(async move {
            if buddy_core::stats::github_activity::record(&url, open)
                .await
                .is_err()
            {
                log::debug!("GitHub open activity was not confirmed; it will not be replayed");
            }
        });
    }

    fn open_with(
        &mut self,
        route: Route,
        cx: &mut Context<Self>,
        record: impl FnOnce(GitHubOpen, &App),
    ) {
        if let Route::Pulls(mode) = route {
            self.open_pr_list(mode, cx);
            return;
        }
        if let Some(open) = open_activity(&self.route, &route) {
            record(open, cx);
        }
        self.navigate(route, cx);
    }

    fn repository_filter(&self, cx: &App) -> RepositoryFilter<'_> {
        if self.route == Route::Repositories && Settings::global(cx).config.ui.show_bookmarked_only
        {
            RepositoryFilter::Bookmarked(self.bookmarks.as_deref())
        } else {
            RepositoryFilter::All
        }
    }

    /// Electron saves the flipped value to its local configuration; a failed
    /// save leaves the filter as the file has it and says why.
    fn toggle_bookmarked_only(&mut self, cx: &mut Context<Self>) {
        self.toggle_bookmarked_only_at(None, cx);
    }

    /// `path` replaces the configured file in tests.
    fn toggle_bookmarked_only_at(
        &mut self,
        path: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        use buddy_core::application_settings::LocalEdit;
        let edit =
            LocalEdit::ShowBookmarkedOnly(!Settings::global(cx).config.ui.show_bookmarked_only);
        let saved = match path {
            Some(path) => Settings::try_update_at(cx, path, |config| edit.apply(config)),
            None => Settings::try_update(cx, |config| edit.apply(config)),
        };
        if let Err(error) = saved {
            self.status = Some(error.to_string());
        }
        cx.notify();
    }

    /// A user request for another GitHub view, optionally bound to the specific
    /// configured account that produced the clicked row in a merged list.
    fn open_in_account(
        &mut self,
        account: Option<AccountScope>,
        route: Route,
        cx: &mut Context<Self>,
    ) {
        self.open_in_account_with(account, route, cx, Self::record_open);
    }

    fn open_in_account_with(
        &mut self,
        account: Option<AccountScope>,
        route: Route,
        cx: &mut Context<Self>,
        record: impl FnOnce(GitHubOpen, &App),
    ) {
        if let Some(target_account) = account
            && self.account.as_ref() != Some(&target_account)
        {
            if !self.pull_account_available(&target_account) {
                self.status = Some("That GitHub account is no longer configured.".into());
                cx.notify();
                return;
            }
            if let Route::Pulls(mode) = route {
                self.open_pr_list(mode, cx);
                return;
            }
            if let Some(open) = open_activity_for_account(
                self.account.as_ref(),
                &self.route,
                Some(&target_account),
                &route,
            ) {
                record(open, cx);
            }
            self.history
                .push((self.account.clone(), self.route.clone()));
            self.account = Some(target_account);
            self.route = route;
            self.active_unseen = None;
            self.invalidate_reviews();
            self.clear_inputs = true;
            self.pending = None;
            self.pending_list = None;
            self.status = None;
            self.data = None;
            self.data_from_disk_cache = false;
            self.reset_pr_detail_state();
            self.error = None;
            self.invalidate_addressing();
            self.update_write_guard();
            self.selection
                .select(self.account.clone(), self.route.key());
            self.hydrate_from_cache(cx);
            self.load(false, false, cx);
            return;
        }
        self.open_with(route, cx, record);
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        while let Some((prev_account, route)) = self.history.pop() {
            let route_account_ok = matches!(route, Route::Pulls(_))
                || prev_account
                    .as_ref()
                    .is_none_or(|account| self.pull_account_available(account));
            if !route_account_ok {
                continue;
            }
            self.cancel_read(cx);
            self.invalidate_reviews();
            self.status = None;
            self.error = None;
            if let Some(account) = prev_account
                && self.pull_account_available(&account)
            {
                self.account = Some(account);
            }
            self.route = route;
            if self
                .active_unseen
                .as_ref()
                .is_some_and(|(mode, _)| self.route != Route::Pulls(*mode))
            {
                self.active_unseen = None;
            }
            self.data = None;
            self.data_from_disk_cache = false;
            self.reset_pr_detail_state();
            self.pending = None;
            self.pending_list = None;
            self.invalidate_addressing();
            self.clear_inputs = true;
            self.selection
                .select(self.account.clone(), self.route.key());
            self.update_write_guard();
            self.hydrate_from_cache(cx);
            self.load(false, false, cx);
            cx.notify();
            return;
        }
        cx.notify();
    }

    fn navigate(&mut self, route: Route, cx: &mut Context<Self>) {
        if self.route == route {
            return;
        }
        self.history
            .push((self.account.clone(), self.route.clone()));
        self.route = route;
        if self
            .active_unseen
            .as_ref()
            .is_some_and(|(mode, _)| self.route != Route::Pulls(*mode))
        {
            self.active_unseen = None;
        }
        self.invalidate_reviews();
        self.clear_inputs = true;
        self.pending = None;
        self.pending_list = None;
        self.status = None;
        self.data = None;
        self.data_from_disk_cache = false;
        self.reset_pr_detail_state();
        self.error = None;
        self.invalidate_addressing();
        self.update_write_guard();
        self.selection
            .select(self.account.clone(), self.route.key());
        self.hydrate_from_cache(cx);
        self.load(false, false, cx);
    }

    fn load(&mut self, force: bool, more: bool, cx: &mut Context<Self>) {
        if !self.active {
            return;
        }
        // J4: any list read, Refresh included, ends the current click.
        self.invalidate_addressing();
        self.cancel_read(cx);
        self.pending = None;
        self.pending_list = None;
        self.selection
            .select(self.account.clone(), self.route.key());
        let Some(ticket) = self.selection.begin() else {
            return;
        };
        let cursor: Option<PageCursor> = if more {
            if self.data_from_disk_cache {
                return;
            }
            self.data.as_ref().and_then(|data| data.next.clone())
        } else {
            // A new page read replaces the banner; Load more keeps it.
            self.invalidate_reviews();
            None
        };
        if more && cursor.is_none() {
            return;
        }
        let route = self.route.clone();
        let load_route = route.clone();
        if !force
            && !more
            && let Some(prefetch) = self.prefetch.clone()
        {
            match &route {
                Route::Pulls(mode) if prefetch.read(cx).is_background_mode_in_flight(*mode) => {
                    self.coalesced_route = Some(Route::Pulls(*mode));
                    self.loading = true;
                    self.error = None;
                    cx.notify();
                    return;
                }
                Route::Repositories
                    if prefetch
                        .read(cx)
                        .is_background_repo_in_flight(&ticket.account) =>
                {
                    self.coalesced_route = Some(Route::Repositories);
                    self.coalesced_repo_commit_seq =
                        Some(prefetch.read(cx).org_repos_commit_seq(&ticket.account));
                    self.loading = true;
                    self.error = None;
                    cx.notify();
                    return;
                }
                _ => {}
            }
        }
        if !more && let Some(prefetch) = self.prefetch.clone() {
            match &route {
                Route::Pulls(mode) => {
                    prefetch.update(cx, |prefetch, _| prefetch.begin_foreground_pulls(*mode));
                    self.foreground_sync = Some(ForegroundSync::Pulls(*mode));
                }
                Route::Repositories => {
                    let repo_acct = ticket.account.clone();
                    prefetch.update(cx, |prefetch, _| {
                        prefetch.begin_foreground_repos(&repo_acct)
                    });
                    self.foreground_sync = Some(ForegroundSync::Repos(repo_acct));
                }
                _ => {}
            }
        }
        let write_key = self.current_write_key();
        let can_unlock = !self.write_busy;
        let days = Settings::global(cx)
            .config
            .pr
            .recently_merged_days
            .clamp(1.0, 3650.0) as u32;
        let cache = crate::data_cache::cache(cx);
        let clear_gen = cache.as_ref().map(|c| c.clear_generation()).unwrap_or(0);
        let accounts = self.pull_list_accounts();
        let cache_key = if more {
            None
        } else {
            data::route_cache_key_for_accounts(Some(&ticket.account), &accounts, &route, days)
        };
        if route == Route::Organization {
            // The quota is read beside the overview, never as part of it.
            if !more {
                self.begin_overview(&ticket, force, cx);
            }
        } else {
            self.overview.reset(None);
        }
        if !more {
            crate::copilot_view::markdown::advance_media_epoch(cx);
        }
        let (abort, registration) = AbortHandle::new_pair();
        self.read_abort = Some(abort);
        self.loading = true;
        self.error = None;
        let account_key = ticket.account.key();
        let is_pulls = matches!(route, Route::Pulls(_));
        let start_revocation_gen = self.clients.revocation_generation();
        let load_accounts = if is_pulls {
            accounts.clone()
        } else {
            vec![ticket.account.clone()]
        };
        let clients = self.clients.clone();
        let client = self.clients.for_account(ticket.account.clone());
        let enterprise_slug = {
            let slug = Settings::global(cx).config.ui.enterprise_slug.trim();
            (!slug.is_empty()).then(|| slug.to_string())
        };
        let rx = Runtime::global(cx).spawn(Abortable::new(
            async move {
                match route {
                    Route::Pulls(mode) => {
                        data::load_pulls_with_cache(clients, accounts, mode, force, days).await
                    }
                    other => {
                        data::load_with_cache(client, other, cursor, force, days, enterprise_slug)
                            .await
                            .map(|(data, cached)| (data, cached, Vec::new()))
                            .map_err(|error| github::MultiAccountPullError {
                                error,
                                revoked_accounts: Vec::new(),
                            })
                    }
                }
            },
            registration,
        ));
        cx.spawn(async move |this, cx| {
            let outcome = rx.await;
            let _ = this.update(cx, |this, cx| {
                let Ok(Ok(result)) = outcome else {
                    if this.selection.accepts(&ticket) {
                        this.loading = false;
                        this.read_abort = None;
                        if let Some(sync) = this.foreground_sync.take()
                            && let Some(prefetch) = this.prefetch.clone()
                        {
                            prefetch.update(cx, |prefetch, cx| match sync {
                                ForegroundSync::Pulls(mode) => {
                                    prefetch.cancel_foreground_pulls(mode, cx)
                                }
                                ForegroundSync::Repos(account) => {
                                    prefetch.end_foreground_repos(&account)
                                }
                            });
                        }
                        cx.notify();
                    }
                    return;
                };
                if this.selection.accepts(&ticket)
                    && let Some(sync) = this.foreground_sync.take()
                    && let Some(prefetch) = this.prefetch.clone()
                {
                    prefetch.update(cx, |prefetch, _| match sync {
                        ForegroundSync::Pulls(mode) => prefetch.end_foreground_pulls(mode),
                        ForegroundSync::Repos(account) => prefetch.end_foreground_repos(&account),
                    });
                }
                let (result, cached_route, revoked_accounts) = match result {
                    Ok((data, cached, revoked)) => (Ok(data), cached, revoked),
                    Err(err) => (Err(err.error), None, err.revoked_accounts),
                };
                let post_load_revocation_generation = this.clients.revocation_generation();
                let accepted_ticket = this.selection.accepts(&ticket);
                let concurrent_revocation = accepted_ticket
                    && result.is_ok()
                    && load_accounts.iter().any(|acct| {
                        !revoked_accounts.contains(acct)
                            && this.clients.is_revoked_since(acct, start_revocation_gen)
                    });
                if concurrent_revocation {
                    this.seen_revocation_generation = post_load_revocation_generation;
                    this.cancel_read(cx);
                    this.data = None;
                    this.data_from_disk_cache = false;
                    this.mode_badges.clear();
                    this.active_unseen = None;
                    this.selection.invalidate();
                    if let Some(prefetch) = this.prefetch.clone() {
                        prefetch.update(cx, |prefetch, cx| prefetch.record_revocation(cx));
                    }
                    if this.active {
                        this.load(true, false, cx);
                    }
                    cx.notify();
                    return;
                }
                if accepted_ticket {
                    this.seen_revocation_generation = post_load_revocation_generation;
                }
                let access_revoked = accepted_ticket
                    && matches!(
                        result,
                        Err(GitHubError::Authentication
                            | GitHubError::Denied
                            | GitHubError::CliUnavailable
                            | GitHubError::NotFound)
                    );
                let accepted = accepted_ticket && result.is_ok();
                let is_not_found = matches!(result, Err(GitHubError::NotFound));
                let repo_counts = if accepted {
                    result.as_ref().ok().and_then(|d| d.repo_counts.clone())
                } else {
                    None
                };
                let pull_sync = if accepted {
                    match (&load_route, &result) {
                        (Route::Pulls(mode), Ok(page_data)) => {
                            let complete = matches!(
                                cached_route,
                                Some(data::CachedRoute::MergedPulls {
                                    truncated: false,
                                    ..
                                })
                            );
                            let urls = page_data
                                .rows
                                .iter()
                                .filter_map(|row| {
                                    row.listed.as_ref().map(|listed| listed.target.web_url())
                                })
                                .collect::<Vec<_>>();
                            Some((*mode, page_data.rows.len(), urls, complete))
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                let pull_error =
                    if accepted_ticket && !access_revoked && revoked_accounts.is_empty() {
                        match (&load_route, &result) {
                            (Route::Pulls(mode), Err(err)) => Some((*mode, err.to_string())),
                            _ => None,
                        }
                    } else {
                        None
                    };
                let repo_sync = (accepted && !more && load_route == Route::Repositories)
                    .then(|| ticket.account.clone());
                let shown = this.receive_load(
                    LoadContext {
                        ticket,
                        force,
                        more,
                        write_key,
                        can_unlock,
                    },
                    result,
                );
                if (access_revoked || !revoked_accounts.is_empty())
                    && let Some(prefetch) = this.prefetch.clone()
                {
                    prefetch.update(cx, |prefetch, cx| prefetch.record_revocation(cx));
                }
                if let Some(cache) = crate::data_cache::cache(cx) {
                    if !this.clients.has_data_cache() {
                        for revoked in &revoked_accounts {
                            let write = cache.invalidate_account(&revoked.key());
                            crate::data_cache::persist(write, cx);
                        }
                        if access_revoked && !is_pulls {
                            let write = cache.invalidate_account(&account_key);
                            crate::data_cache::persist(write, cx);
                        }
                    } else if access_revoked && !is_pulls && is_not_found {
                        // `cache.rs` already evicted Authentication/Denied/CliUnavailable
                        // synchronously; single-account NotFound needs disk eviction here.
                        let write = cache.invalidate_account(&account_key);
                        crate::data_cache::persist(write, cx);
                    }
                }
                if accepted
                    && let (Some(key), Some(cached)) = (cache_key, cached_route)
                    && let Some(cache) = crate::data_cache::cache(cx)
                {
                    let now_ms = jiff::Timestamp::now().as_millisecond();
                    let write = cache.put(clear_gen, key, &cached, now_ms);
                    crate::data_cache::persist(write, cx);
                }
                if let Some((repo, counts)) = repo_counts
                    && let Some(cache) = crate::data_cache::cache(cx)
                {
                    let counts_key = buddy_core::data_cache::repo_counts_cache_key(
                        &account_key,
                        &repo.full_name(),
                    );
                    let now_ms = jiff::Timestamp::now().as_millisecond();
                    let write = cache.put(clear_gen, counts_key, &counts, now_ms);
                    crate::data_cache::persist(write, cx);
                }
                if let Some((mode, count, urls, complete)) = pull_sync
                    && let Some(prefetch) = this.prefetch.clone()
                {
                    prefetch.update(cx, |prefetch, cx| {
                        prefetch.record_foreground_pulls(
                            crate::github_prefetch::ForegroundPullLoad {
                                accounts: &load_accounts,
                                days,
                                mode,
                                count,
                                urls,
                                complete,
                                clear_gen,
                            },
                            cx,
                        );
                    });
                }
                if let Some((mode, err_text)) = pull_error
                    && let Some(prefetch) = this.prefetch.clone()
                {
                    prefetch.update(cx, |prefetch, cx| {
                        prefetch.record_foreground_pull_error(mode, err_text, cx);
                    });
                }
                if let Some(repo_account) = repo_sync
                    && let Some(prefetch) = this.prefetch.clone()
                {
                    prefetch.update(cx, |prefetch, cx| {
                        prefetch.record_foreground_repos(&repo_account, clear_gen, cx);
                    });
                }
                // The workbench ranks activity against the shown list, and org
                // insights (members, open PRs, commits today, top contributors)
                // load beside it without delaying the repository list.
                if let Some(repositories) = shown {
                    this.load_org_insights(repositories.clone(), force, cx);
                    this.load_workbench(repositories, force, cx);
                }
                // B1: the banner is read after the page is shown, on its own.
                this.prefetch_visible_avatars(cx);
                this.ensure_reviews(cx);
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    /// Apply a page read. An organization overview returns its repositories
    /// for the workbench, which is read after the list is shown.
    fn receive_load(
        &mut self,
        request: LoadContext,
        result: Result<PageData, GitHubError>,
    ) -> Option<Vec<github::RepositorySummary>> {
        if !self.selection.accepts(&request.ticket) {
            return None;
        }
        self.loading = false;
        self.read_abort = None;
        let mut shown = None;
        match result {
            Ok(mut data) => {
                if !request.more {
                    self.data_from_disk_cache = false;
                }
                // The list's rows are replaced or extended.
                self.invalidate_addressing();
                if self.route == Route::Organization && !request.more {
                    shown = Some(std::mem::take(&mut data.repositories));
                }
                if request.more
                    && let Some(previous) = &mut self.data
                {
                    previous.rows.append(&mut data.rows);
                    if let (Some(prev_files), Some(mut new_files)) =
                        (&mut previous.pr_files, data.pr_files)
                    {
                        prev_files.append(&mut new_files);
                    }
                    previous.next = data.next;
                    previous.warnings.extend(data.warnings);
                } else {
                    self.data = Some(data);
                }
                self.remember_repo_display_names();
                if let Route::Pulls(mode) = self.route
                    && let Some(data) = &self.data
                {
                    self.mode_badges
                        .insert(mode.key().into(), (data.rows.len(), Instant::now()));
                }
                if request.force
                    && request.can_unlock
                    && !self.write_busy
                    && let Some(key) = &request.write_key
                    && self.write_locks.get(key) == Some(&self.route)
                {
                    self.write_locks.remove(key);
                }
                self.conversation_generation = self.conversation_generation.wrapping_add(1);
                self.update_write_guard();
            }
            Err(error) => {
                self.invalidate_addressing();
                if matches!(
                    error,
                    GitHubError::Authentication
                        | GitHubError::Denied
                        | GitHubError::CliUnavailable
                        | GitHubError::NotFound
                ) {
                    // Never keep cached private rows visible after access is revoked or denied.
                    self.data = None;
                    self.data_from_disk_cache = false;
                    self.mode_badges.clear();
                    self.active_unseen = None;
                    if !matches!(self.route, Route::Pulls(_)) {
                        self.clients
                            .for_account(request.ticket.account.clone())
                            .invalidate_memory();
                    }
                }
                self.error = Some(error.to_string());
            }
        }
        shown
    }

    pub(super) fn supports_view_mode(&self) -> bool {
        matches!(
            self.route,
            Route::Pulls(_)
                | Route::Repository(
                    _,
                    RepoTab::Pulls | RepoTab::ClosedPulls | RepoTab::Issues | RepoTab::ClosedIssues
                )
        )
    }

    fn remember_repo_display_names(&mut self) {
        let Some(data) = &self.data else {
            return;
        };
        if let Route::Repository(repo, _) = &self.route
            && let Some(full_name) = &data.repo_display_name
            && github::RepositoryRef::parse(full_name).ok().as_ref() == Some(repo)
        {
            self.repo_display_names
                .insert(repo.clone(), full_name.clone());
        }
        for row in &data.rows {
            if let Some((repo_ref, full_name)) = &row.repo_bookmark
                && github::RepositoryRef::parse(full_name).ok().as_ref() == Some(repo_ref)
            {
                self.repo_display_names
                    .insert(repo_ref.clone(), full_name.clone());
            }
            if let Some(listed) = &row.listed
                && let Some(full_name) = &listed.repo_full_name
                && github::RepositoryRef::parse(full_name).ok().as_ref()
                    == Some(&listed.target.repository)
            {
                self.repo_display_names
                    .insert(listed.target.repository.clone(), full_name.clone());
            }
        }
    }

    pub(super) fn current_repo_display_name(&self) -> Option<&str> {
        self.data
            .as_ref()
            .and_then(|d| d.repo_display_name.as_deref())
            .or_else(|| {
                let Route::Repository(repo, _) = &self.route else {
                    return None;
                };
                self.repo_display_names.get(repo).map(String::as_str)
            })
    }

    fn current_view_mode_key(&self) -> Option<String> {
        match &self.route {
            Route::Pulls(mode) => Some(github::backend::page_key(*mode)),
            Route::Repository(repo, RepoTab::Pulls | RepoTab::ClosedPulls) => {
                let target = github::BookmarkTarget::from_validated(
                    repo,
                    self.current_repo_display_name(),
                    self.account.as_ref().map(AccountScope::organization),
                );
                Some(github::backend::repo_pulls_page_key(
                    &target.owner,
                    &target.repo,
                ))
            }
            Route::Repository(repo, RepoTab::Issues | RepoTab::ClosedIssues) => {
                let target = github::BookmarkTarget::from_validated(
                    repo,
                    self.current_repo_display_name(),
                    self.account.as_ref().map(AccountScope::organization),
                );
                Some(github::backend::repo_issues_page_key(
                    &target.owner,
                    &target.repo,
                ))
            }
            _ => None,
        }
    }

    fn choose_view(&mut self, view: ViewMode, cx: &mut Context<Self>) {
        self.choose_view_at(view, None, cx);
    }

    fn choose_view_at(
        &mut self,
        view: ViewMode,
        path: Option<&std::path::Path>,
        cx: &mut Context<Self>,
    ) {
        let Some(page_key) = self.current_view_mode_key() else {
            return;
        };
        let saved = match path {
            Some(path) => Settings::update_at(cx, path, |config| {
                github::backend::set_view_mode_for_key(config, &page_key, view)
            }),
            None => Settings::update(cx, |config| {
                github::backend::set_view_mode_for_key(config, &page_key, view)
            }),
        };
        if !saved {
            return;
        }
        self.view_mode = view;
        if !cx.has_global::<Runtime>() {
            return;
        }
        let url = buddy_core::convex_data::convex_url();
        let rx = Runtime::global(cx).spawn(async move {
            github::backend::save_view_mode_for_key(&url, &page_key, view).await
        });
        cx.spawn(async move |this, cx| {
            if let Ok(result) = rx.await {
                this.update(cx, |this, cx| {
                    this.status = Some(if result.is_ok() {
                        "View preference saved".into()
                    } else {
                        "View preference saved on this device; Convex sync is unavailable.".into()
                    });
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn prepare(&mut self, action: WriteAction, cx: &mut Context<Self>) {
        self.update_write_guard();
        if self.write_busy || self.must_reload {
            return;
        }
        self.pending_nudge = None;
        match PendingWrite::new(&self.selection, action) {
            Ok(pending) => {
                self.pending = Some(pending);
                self.pending_list = None;
            }
            Err(error) => self.status = Some(error.to_string()),
        }
        cx.notify();
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        if self.write_busy {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        let origin = self.pending_list.take();
        let listed = origin.is_some();
        let approval = matches!(pending.action(), WriteAction::Approve { .. });
        let account = pending.account().clone();
        let resource = pending.action().pull().clone();
        let submitted_draft = match pending.action() {
            WriteAction::Comment { body, .. } | WriteAction::Reply { body, .. } => {
                Some(body.clone())
            }
            _ => None,
        };
        let recovery = match pending.action() {
            WriteAction::Approve { .. } | WriteAction::RequestCopilot { .. } => {
                Route::Pull(resource.clone(), PullTab::Reviews)
            }
            WriteAction::Reply { thread, .. } => Route::Thread(data::ThreadRefKey(thread.clone())),
            WriteAction::Resolve { .. } => Route::Pull(resource.clone(), PullTab::Threads),
            WriteAction::React { .. } if matches!(self.route, Route::Thread(_)) => {
                self.route.clone()
            }
            _ => Route::Pull(resource.clone(), PullTab::Conversation),
        };
        let review_kind = match pending.action() {
            WriteAction::RequestCodeRabbit { .. } => Some(github::ReviewKind::CodeRabbit),
            WriteAction::RequestCopilot { .. } => Some(github::ReviewKind::Copilot),
            _ => None,
        };
        let is_inline_reply = matches!(pending.action(), WriteAction::Reply { .. })
            && matches!(self.route, Route::Pull(_, PullTab::Conversation));
        let auto_reload_after_write = matches!(
            pending.action(),
            WriteAction::Comment { .. }
                | WriteAction::Reply { .. }
                | WriteAction::Approve { .. }
                | WriteAction::Resolve { .. }
        );
        let action = pending.action().clone();
        let confirmed = match origin {
            Some(origin) => {
                let available = self.pull_account_available(origin.account());
                origin.confirm(&self.selection, pending, available)
            }
            None => pending.confirm(&self.selection),
        };
        let confirmed = match confirmed {
            Ok(confirmed) => confirmed,
            Err(error) => {
                self.status = Some(error.to_string());
                return;
            }
        };
        self.cancel_read(cx);
        self.write_busy = true;
        let write_key = write_lock_key(&account, &resource);
        self.write_locks.insert(write_key.clone(), recovery);
        if listed {
            self.start_row_write(&write_key, &action);
        }
        let client = self.clients.for_account(account.clone());
        let watched_resource = resource.clone();
        let rx = Runtime::global(cx).spawn(async move {
            let watch = if let Some(kind) = review_kind {
                Some(client.review_checkpoint(&watched_resource, kind).await)
            } else {
                None
            };
            (client.execute(confirmed).await, watch)
        });
        cx.spawn(async move |this, cx| {
            let (result,watch) = rx.await.unwrap_or((Err(GitHubError::UnknownWriteResult),None));
            this.update(cx, |this, cx| {
                this.write_busy = false;
                if result.is_ok() && let Some(watch)=watch {
                    match watch {
                        Ok(watch)=>this.track_review(watch),
                        Err(_)=>{if let Some(kind)=review_kind {this.set_review_status((write_key.clone(),kind),format!("{} review requested; automatic monitoring is unavailable. Check Reviews and Conversation.",kind.label()));}}
                    }
                }
                // The write continues across navigation, but its feedback cannot leak into another account.
                if result
                    .as_ref()
                    .is_err_and(|error| *error != GitHubError::UnknownWriteResult)
                {
                    this.write_locks.remove(&write_key);
                }
                this.update_write_guard();
                let shown = this.account.as_ref() == Some(&account);
                if listed {
                    // Mark only rows owned by the approving account.
                    this.finish_row_write(&write_key, &account, approval, &result);
                    cx.notify();
                    return;
                }
                if !shown {
                    cx.notify();
                    return;
                }
                match result {
                    Ok(receipt) => {
                        let same_pr = this.current_write_key().as_ref() == Some(&write_key);
                        if same_pr {
                            if is_inline_reply {
                                this.clear_reply_draft = submitted_draft;
                                this.reply_target = None;
                            } else {
                                this.clear_draft = submitted_draft;
                            }
                        }
                        if same_pr
                            && let WriteAction::React {
                                comment,
                                reaction,
                                remove,
                            } = &action
                            && this.apply_reaction_toggle_in_place(comment.id(), *reaction, *remove)
                        {
                            // Cancel any in-flight read started before or during the reaction
                            // write so a stale response cannot overwrite the acknowledged toggle.
                            this.cancel_read(cx);
                            this.write_locks.remove(&write_key);
                            this.update_write_guard();
                            this.status = Some(format!(
                                "{} · {} #{}.",
                                receipt.label,
                                resource.repository.full_name(),
                                resource.number
                            ));
                        } else if same_pr && auto_reload_after_write && this.active {
                            this.write_locks
                                .insert(write_key.clone(), this.route.clone());
                            this.status = Some(format!(
                                "{} · {} #{}. Refreshing…",
                                receipt.label,
                                resource.repository.full_name(),
                                resource.number
                            ));
                            this.load(true, false, cx);
                        } else {
                            this.status = Some(format!(
                                "{} · {} #{}. Refresh to load the updated result.",
                                receipt.label,
                                resource.repository.full_name(),
                                resource.number
                            ));
                        }
                    }
                    Err(error) => {
                        this.status = Some(error.to_string());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// The PR the shown page writes to, if it is a PR's page or thread.
    fn current_pull(&self) -> Option<&PullRef> {
        match &self.route {
            Route::Pull(pull, _) => Some(pull),
            Route::Thread(thread) => Some(thread.0.pull()),
            _ => None,
        }
    }

    fn current_write_key(&self) -> Option<String> {
        self.write_key(self.current_pull()?)
    }

    /// The key a write to `pull` is locked under for the shown account.
    fn write_key(&self, pull: &PullRef) -> Option<String> {
        Some(write_lock_key(self.account.as_ref()?, pull))
    }

    /// Whether a write to `pull` for `account` succeeded or ended uncertainly
    /// and waits for a forced reload of its recovery route.
    pub(super) fn write_locked_for(&self, account: &AccountScope, pull: &PullRef) -> bool {
        self.write_locks
            .contains_key(&write_lock_key(account, pull))
    }

    /// Whether a write to `pull` for the shown account succeeded or ended
    /// uncertainly and waits for a forced reload of its recovery route. The
    /// PR page and the PR list rows both refuse writes to it until then.
    fn write_locked(&self, pull: &PullRef) -> bool {
        self.account
            .as_ref()
            .is_some_and(|account| self.write_locked_for(account, pull))
    }

    fn update_write_guard(&mut self) {
        self.must_reload = self
            .current_pull()
            .is_some_and(|pull| self.write_locked(pull));
    }

    /// Apply an acknowledged reaction add/remove directly to the loaded
    /// conversation or thread rows so paginated `Load more` pages stay intact.
    fn apply_reaction_toggle_in_place(
        &mut self,
        comment_id: &str,
        reaction: github::Reaction,
        remove: bool,
    ) -> bool {
        let Some(data) = &mut self.data else {
            return false;
        };
        let mut updated = false;
        if let Some(conv) = &mut data.pr_conversation {
            for comment in &mut conv.comments {
                if comment.reference.id() == comment_id {
                    toggle_reaction_groups(&mut comment.reactions, reaction, remove);
                    updated = true;
                }
            }
            for thread in &mut conv.threads {
                for comment in &mut thread.comments.items {
                    if comment.reference.id() == comment_id {
                        toggle_reaction_groups(&mut comment.reactions, reaction, remove);
                        updated = true;
                    }
                }
            }
        }
        for row in &mut data.rows {
            if row.comment.as_ref().is_some_and(|c| c.id() == comment_id) {
                toggle_reaction_groups(&mut row.reactions, reaction, remove);
                updated = true;
            }
        }
        updated
    }

    fn pull_list_header(&self, mode: PrMode, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use gpui_kit::assets::IconName;
        use gpui_kit::component::Sizable as _;
        let title = if mode == PrMode::MyPrs {
            "My Pull Requests"
        } else {
            mode.label()
        };
        let active_filter = self.filter.read(cx).value().to_string();
        let show_filter_badge = !self.show_list_tools && !active_filter.is_empty();
        let filter_badge_label = format_filter_badge_label(&active_filter);
        let filter_badge_tooltip =
            format!("Filter: {active_filter:?} (click to show filters and edit or clear)");
        h_flex()
            .gap_2()
            .h(zpx(36.))
            .flex_shrink_0()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(zpx(16.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .text_color(crate::theme::BuddyPalette::global(cx).text_heading)
                    .child(title),
            )
            .children(show_filter_badge.then(|| {
                Button::new("github-active-filter")
                    .xsmall()
                    .label(filter_badge_label.clone())
                    .tooltip(filter_badge_tooltip.clone())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_list_tools = true;
                        cx.notify();
                    }))
            }))
            .child(
                Button::new("github-list-tools")
                    .small()
                    .flex_shrink_0()
                    .icon(IconName::ListFilter)
                    .label("Filters & navigation")
                    .selected(self.show_list_tools)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_list_tools = !this.show_list_tools;
                        cx.notify();
                    })),
            )
            .children((!self.show_list_tools).then(|| {
                Button::new("github-list-refresh")
                    .small()
                    .flex_shrink_0()
                    .icon(IconName::RefreshCw)
                    .accessibility_label("Refresh pull requests")
                    .tooltip("Refresh pull requests")
                    .disabled(self.loading || self.write_busy)
                    .on_click(cx.listener(|this, _, _, cx| this.load(true, false, cx)))
            }))
            .into_any_element()
    }

    fn empty_pull_list(cx: &App) -> gpui_kit::AnyElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap_3()
            .text_color(muted)
            .child(
                gpui_kit::component::Icon::new(gpui_kit::assets::IconName::GitPullRequest)
                    .size(zpx(48.))
                    .text_color(muted.opacity(0.5)),
            )
            .child(div().text_size(zpx(16.)).child("No pull requests found"))
            .child(div().text_size(zpx(13.)).child("All clear! ✨"))
            .into_any_element()
    }

    fn top(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut top = v_flex().gap_2();
        top = top.child(
            h_flex().flex_wrap().gap_2().children(
                Settings::global(cx)
                    .config
                    .github
                    .accounts
                    .iter()
                    .enumerate()
                    .filter_map(|(index, account)| {
                        let scope = AccountScope::from_account(account).ok()?;
                        let selected = self.account.as_ref() == Some(&scope);
                        Some(
                            Button::new(format!("github-account-{index}"))
                                .label(format!("{} / {}", account.org, account.username))
                                .selected(selected)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.change_account(Some(scope.clone()), cx)
                                })),
                        )
                    }),
            ),
        );
        let routes = [
            (Route::Repositories, "Repositories"),
            (Route::Organization, "Organization"),
            (Route::Members, "People"),
            (Route::Teams, "Teams"),
        ];
        top = top.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .children(
                    crate::github_prefetch::SIDEBAR_PR_MODES
                        .into_iter()
                        .filter(|_| !self.shell_navigation)
                        .map(|mode| {
                            let badge = self.mode_badge_summary(mode, cx);
                            Button::new(format!("github-mode-{}", mode.key()))
                                .label(
                                    badge
                                        .as_ref()
                                        .map(|b| format!("{} ({})", mode.label(), b.count))
                                        .unwrap_or_else(|| mode.label().into()),
                                )
                                .tooltip(
                                    badge
                                        .map(|b| b.tooltip)
                                        .unwrap_or_else(|| "Not loaded".into()),
                                )
                                .selected(self.route == Route::Pulls(mode))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.open_pr_list(mode, cx)),
                                )
                        }),
                )
                .children(
                    routes
                        .into_iter()
                        .enumerate()
                        .map(|(index, (route, label))| {
                            Button::new(format!("github-route-{index}"))
                                .label(label)
                                .selected(self.route == route)
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.open(route.clone(), cx)),
                                )
                        }),
                ),
        );
        top.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(
                    Button::new("github-back")
                        .label("Back")
                        .disabled(self.history.is_empty())
                        .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
                )
                .child(
                    Button::new("github-refresh")
                        .label(if self.loading {
                            "Loading…"
                        } else {
                            "Refresh"
                        })
                        .disabled(self.loading || self.write_busy)
                        .on_click(cx.listener(|this, _, _, cx| this.load(true, false, cx))),
                )
                .child(
                    div().flex_1().min_w(zpx(160.0)).child(
                        v_flex()
                            .gap_1()
                            .child("Filter loaded items")
                            .child(Input::new(&self.filter)),
                    ),
                ),
        )
    }
}

impl Render for GitHubView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.clear_inputs {
            self.filter
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.draft
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.reply_draft
                .update(cx, |input, cx| input.set_value("", window, cx));
            self.clear_inputs = false;
            self.nudge_email
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if let Some(submitted) = self.clear_draft.take()
            && self.draft.read(cx).value().as_ref() == submitted
        {
            self.draft
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if let Some(submitted) = self.clear_reply_draft.take()
            && self.reply_draft.read(cx).value().as_ref() == submitted
        {
            self.reply_draft
                .update(cx, |input, cx| input.set_value("", window, cx));
        }
        if let Some(page_key) = self.current_view_mode_key() {
            let config = &Settings::global(cx).config;
            self.view_mode = github::backend::view_mode_for_key(config, &page_key)
                .or_else(|| {
                    // Fallback to lowercased key if a repo route was previously saved before display casing loaded.
                    let lower = page_key.to_ascii_lowercase();
                    (lower != page_key)
                        .then(|| github::backend::view_mode_for_key(config, &lower))
                        .flatten()
                })
                .unwrap_or(ViewMode::Card);
        }
        let pull_list = self.shell_navigation && matches!(self.route, Route::Pulls(_));
        let mut content = v_flex()
            .id("github-workspace")
            .size_full()
            .min_h_0()
            .gap_3()
            .px(zpx(if pull_list { 24. } else { 16. }))
            .py(zpx(16.))
            .capture_key_down(cx.listener(|this, event, _, cx| this.handle_key_down(event, cx)));
        if pull_list && let Route::Pulls(mode) = self.route {
            content = content.child(self.pull_list_header(mode, cx));
        }
        if !pull_list || self.show_list_tools {
            content = content.child(self.top(cx));
        }
        if self.account.is_none() {
            return content.child("Add a GitHub account in Settings, then return here.");
        }
        content = content.child(self.route_tabs(cx));
        if let Some(status) = &self.status {
            content = content.child(div().child(status.clone()));
        }
        if let Some(warning) = &self.backend_warning {
            content = content.child(div().child(warning.clone()));
        }
        if let Some(error) = &self.error {
            content = content.child(div().child(error.clone()));
        }
        if self.loading {
            content = content.child("Loading GitHub…");
        }
        if let Some(pending) = &self.pending {
            content = content.child(
                v_flex()
                    .id("github-confirmation")
                    .max_h(zpx(260.0))
                    .overflow_y_scrollbar()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(format!(
                        "Confirm as {} / {}",
                        pending.account().organization(),
                        pending.account().username()
                    ))
                    .child(format!(
                        "{} · {} #{}",
                        pending.action().label(),
                        pending.action().pull().repository.full_name(),
                        pending.action().pull().number
                    ))
                    .child(div().whitespace_normal().child(match pending.action() {
                        WriteAction::Comment { body, .. } | WriteAction::Reply { body, .. } => {
                            body.clone()
                        }
                        WriteAction::Approve { head_sha, .. } => {
                            format!("Approve commit {head_sha}")
                        }
                        WriteAction::RequestCodeRabbit { .. } => {
                            "Post @coderabbitai full review".into()
                        }
                        WriteAction::RequestCopilot { .. } => {
                            "Request a review from Copilot on GitHub.".into()
                        }
                        WriteAction::Resolve { resolved, .. } => {
                            if *resolved {
                                "Resolve this review thread.".into()
                            } else {
                                "Reopen this review thread.".into()
                            }
                        }
                        WriteAction::React {
                            reaction, remove, ..
                        } => {
                            if *remove {
                                format!("Remove {} from this comment.", reaction.label())
                            } else {
                                format!("Add {} to this comment.", reaction.label())
                            }
                        }
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("github-confirm")
                                    .label("Confirm action")
                                    .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                            )
                            .child(Button::new("github-cancel").label("Cancel").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.pending = None;
                                    this.pending_list = None;
                                    cx.notify();
                                }),
                            )),
                    ),
            );
        }
        content = content.child(self.nudge_confirmation(cx));
        if let Some(route) = self
            .current_write_key()
            .and_then(|key| self.write_locks.get(&key))
            .cloned()
        {
            content = content.child(
                Button::new("github-check-previous-action")
                    .label("Reload the previous action's result")
                    .disabled(self.write_busy || self.loading)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if this.route != route {
                            this.history
                                .push((this.account.clone(), this.route.clone()));
                            this.route = route.clone();
                            this.data = None;
                            this.clear_inputs = true;
                            this.selection
                                .select(this.account.clone(), this.route.key());
                        }
                        this.load(true, false, cx);
                    })),
            );
        }
        if let Some(data) = &self.data {
            let mut heading = h_flex()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_3()
                .children(
                    (!pull_list).then(|| div().text_size(zpx(20.)).child(data.title.clone())),
                );
            if self.supports_view_mode()
                && (!pull_list || !data.rows.is_empty() || self.show_list_tools)
            {
                heading = heading.child(self.view_mode_toggle(cx));
            }
            if let Some(limit) = self.shown_rate_limit() {
                heading = heading.child(self.rate_limit_gauge(limit, cx));
            }
            let mut body = v_flex()
                .id(format!("github-page-{}", self.route.key()))
                .gap_2()
                .child(heading);
            for warning in &data.warnings {
                body = body.child(div().child(warning.clone()));
            }
            if !matches!(self.route, Route::Pull(_, _) | Route::Issue(_, _))
                && let Some(description) = &data.description
            {
                body = body.child(div().whitespace_normal().child(description.clone()));
            }
            if matches!(self.route, Route::Issue(_, _))
                && let Some(meta) = &data.issue_meta
            {
                body = body.child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_2()
                        .child(controls::pill_badge(
                            meta.state.clone(),
                            meta.state.eq_ignore_ascii_case("open"),
                            cx,
                        ))
                        .child(
                            div()
                                .text_size(zpx(12.0))
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("@{}", meta.author)),
                        ),
                );
            }
            body = body.child(self.actions(cx));
            if let Some(reviews) = self.ai_reviews(cx) {
                body = body.child(reviews);
            }
            if matches!(self.route, Route::Pull(_, PullTab::Conversation))
                && let Some(pull) = &data.pull
            {
                body = body.child(self.render_pr_overview(pull, cx));
            }
            if matches!(self.route, Route::Issue(_, _))
                && let Some(issue) = &data.issue
            {
                body = body.child(self.render_issue_body(issue, cx));
            }
            if let Some(workbench) = self.workbench(cx) {
                body = body.child(workbench);
            }
            if let Some(org_overview) = &data.org_overview {
                body = body.child(self.render_org_overview(org_overview, cx));
            }
            if let Some(user_overview) = &data.user_overview {
                body = body.child(self.render_user_overview_top(user_overview, cx));
            }
            if !data.contribution_days.is_empty() {
                body = body.child(self.contributions(&data.contribution_days, cx));
            }
            if let Some(user_overview) = &data.user_overview {
                body = body.child(self.render_user_copilot_section(user_overview, cx));
            }
            let query = self.filter.read(cx).value().to_lowercase();
            let repository_filter = self.repository_filter(cx);
            let custom_pr_body = match self.route {
                Route::Pull(_, PullTab::Conversation) => {
                    if let Some(pull) = &data.pull {
                        body = body.child(self.render_pr_history_summary(
                            pull,
                            data.pr_conversation.as_ref(),
                            cx,
                        ));
                    }
                    if let Some(conv) = &data.pr_conversation {
                        body = body.child(self.render_pr_conversation(conv, &query, cx));
                        true
                    } else {
                        false
                    }
                }
                Route::Pull(_, PullTab::Checks) => {
                    if let Some(rollup) = &data.pr_checks {
                        body = body.child(self.render_pr_checks(rollup, &query, cx));
                        true
                    } else {
                        false
                    }
                }
                Route::Pull(_, PullTab::Files) | Route::Commit(_, _) => {
                    if let Some(files) = &data.pr_files {
                        body = body.child(self.render_pr_files(
                            files,
                            data.next.is_some(),
                            &query,
                            cx,
                        ));
                        true
                    } else {
                        false
                    }
                }
                Route::Pull(_, PullTab::History) => {
                    if let Some(pull) = &data.pull {
                        body = body.child(self.render_pr_history_summary(pull, None, cx));
                    }
                    false
                }
                _ => false,
            };
            if !custom_pr_body {
                let visible = visible_rows(&data.rows, &query, repository_filter);
                if let RepositoryFilter::Bookmarked(_) = repository_filter {
                    body = body.child(format!(
                        "Bookmarked only: {} of {} loaded repositories",
                        visible.len(),
                        data.rows.len()
                    ));
                }
                if self.shows_table() && !visible.is_empty() {
                    body = body.child(self.table_header(cx));
                    for &index in &visible {
                        body = body.child(self.table_row(index, &data.rows[index], cx));
                    }
                } else {
                    for &index in &visible {
                        body = body.child(self.row(index, &data.rows[index], cx));
                    }
                }
                if pull_list
                    && !self.loading
                    && visible.is_empty()
                    && query.is_empty()
                    && data.next.is_none()
                    && self.error.is_none()
                    && data.warnings.is_empty()
                {
                    body = body.child(Self::empty_pull_list(cx));
                } else if !self.loading && visible.is_empty() && self.lists_rows() {
                    body = body.child(match repository_filter {
                        _ if !query.is_empty() => "No loaded items match this filter.",
                        RepositoryFilter::Bookmarked(None) => {
                            "Bookmarks are not loaded. Reopen GitHub to retry, or turn off Bookmarked only."
                        }
                        RepositoryFilter::Bookmarked(Some(_)) => "No bookmarked repos",
                        RepositoryFilter::All => "No items for this account and view.",
                    });
                }
            }
            if data.next.is_some() && !matches!(self.route, Route::Pull(_, PullTab::Conversation)) {
                body = body.child(
                    Button::new("github-load-more")
                        .label("Load more")
                        .disabled(self.loading)
                        .on_click(cx.listener(|this, _, _, cx| this.load(false, true, cx))),
                );
            }
            content = content.child(body.flex_1().min_h_0().overflow_y_scrollbar());
        }
        content
    }
}

impl GitHubView {
    fn reset_pr_detail_state(&mut self) {
        self.conversation_filter = pr_detail::ConversationFilter::All;
        self.show_resolved_threads = true;
        self.collapsed_files.clear();
        self.conversation_more_loading = false;
        self.reply_target = None;
    }

    fn handle_key_down(&mut self, event: &gpui_kit::KeyDownEvent, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        if key == "escape" {
            if self.pending.is_some() {
                self.pending = None;
                self.pending_list = None;
                cx.notify();
            } else if self.reply_target.is_some() {
                self.reply_target = None;
                cx.notify();
            } else if self.nudge_editing {
                self.nudge_editing = false;
                cx.notify();
            }
            return;
        }
        let send_shortcut = key == "enter"
            && (event.keystroke.modifiers.secondary(cx) || event.keystroke.modifiers.control);
        if !send_shortcut
            || self.write_busy
            || self.must_reload
            || self.loading
            || self.pending.is_some()
        {
            return;
        }
        if let Some(thread) = self.reply_target.clone() {
            let body = self.reply_draft.read(cx).value().to_string();
            if !body.trim().is_empty() {
                self.prepare(WriteAction::Reply { thread, body }, cx);
            }
            return;
        }
        match &self.route {
            Route::Pull(pull, PullTab::Conversation) => {
                let body = self.draft.read(cx).value().to_string();
                if !body.trim().is_empty() {
                    self.prepare(
                        WriteAction::Comment {
                            pull: pull.clone(),
                            body,
                        },
                        cx,
                    );
                }
            }
            Route::Thread(thread) => {
                let body = self.draft.read(cx).value().to_string();
                if !body.trim().is_empty() {
                    self.prepare(
                        WriteAction::Reply {
                            thread: thread.0.clone(),
                            body,
                        },
                        cx,
                    );
                }
            }
            _ => {}
        }
    }

    /// Whether the shown page is a list of rows, and so has an empty state.
    /// The AI Reviews tab shows its runs and its own empty state instead.
    fn lists_rows(&self) -> bool {
        !matches!(self.route, Route::Pull(_, PullTab::AiReviews))
    }

    fn account_available(account: &Option<AccountScope>, cx: &App) -> bool {
        let mut configured = Settings::global(cx)
            .config
            .github
            .accounts
            .iter()
            .filter_map(|account| AccountScope::from_account(account).ok());
        match account {
            Some(account) => configured.any(|scope| &scope == account),
            None => configured.next().is_none(),
        }
    }

    pub(crate) fn assistant_context(&self) -> crate::assistant_context::AssistantContext {
        use crate::assistant_context::AssistantContext;
        let (kind, summary) = match &self.route {
            Route::Pull(pull, tab) => (
                "pr-detail",
                format!(
                    "Pull Request #{} in {} ({tab:?})",
                    pull.number,
                    pull.repository.full_name()
                ),
            ),
            Route::Thread(thread) => (
                "pr-detail",
                format!(
                    "Review thread on Pull Request #{} in {}",
                    thread.0.pull().number,
                    thread.0.pull().repository.full_name()
                ),
            ),
            Route::Repository(repo, tab) => (
                "repo-detail",
                format!("Repository {} ({tab:?})", repo.full_name()),
            ),
            Route::Issue(repo, number) => {
                ("other", format!("Issue #{number} in {}", repo.full_name()))
            }
            Route::Commit(repo, sha) => ("other", format!("Commit {sha} in {}", repo.full_name())),
            Route::Pulls(mode) => ("pr-list", format!("Pull Requests: {mode:?}")),
            route => ("other", format!("GitHub: {route:?}")),
        };
        let mut distinct_scopes: Vec<&AccountScope> = Vec::new();
        if matches!(self.route, Route::Pulls(_))
            && let Some(page) = &self.data
        {
            for row in &page.rows {
                if let Some(account) = &row.account
                    && !distinct_scopes.contains(&account)
                {
                    distinct_scopes.push(account);
                }
            }
        }
        let multi_account = distinct_scopes.len() > 1;
        // Stream into a bounded snapshot rather than copying a whole large diff.
        // Never include rows from a multi-scope merged PR list in assistant context.
        let details = if multi_account {
            String::new()
        } else {
            self.data
                .as_ref()
                .map(|page| {
                    let mut extra = Vec::new();
                    pr_detail::append_pr_assistant_text(page, &mut extra);
                    std::iter::once(page.title.as_str())
                        .chain(page.description.as_deref())
                        .chain(page.rows.iter().flat_map(|row| {
                            [
                                Some(row.title.as_str()),
                                Some(row.detail.as_str()),
                                row.body.as_deref(),
                            ]
                            .into_iter()
                            .flatten()
                        }))
                        .chain(extra.iter().map(String::as_str))
                        .flat_map(|text| text.chars().chain(std::iter::once('\n')))
                        .take(32_000)
                        .collect::<String>()
                })
                .unwrap_or_default()
        };
        let account = if multi_account {
            None
        } else if distinct_scopes.len() == 1 {
            Some(distinct_scopes[0].username().to_string())
        } else {
            self.account
                .as_ref()
                .map(|account| account.username().to_string())
        };
        AssistantContext {
            kind,
            summary,
            details,
            account,
            multi_account,
        }
    }
}

impl GitHubView {
    pub(crate) fn destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        cx: &gpui_kit::App,
    ) -> crate::shell::navigation::Destination {
        let route = self.route.clone();
        let account = self.account.clone();
        let _ = cx;
        if let Route::Pulls(mode) = route {
            let had_accounts = !Self::configured_accounts_from_settings(cx).is_empty();
            return crate::shell::navigation::Destination {
                key: format!("github:pulls:{}", mode.key()),
                label: mode.label().into(),
                section: Some(crate::app::Section::GitHub),
                badge: None,
                available: std::rc::Rc::new(move |cx| {
                    !had_accounts || !Self::configured_accounts_from_settings(cx).is_empty()
                }),
                close: std::rc::Rc::new(|_| {}),
                restore: std::rc::Rc::new(move |window, cx| {
                    let _ = window;
                    entity.update(cx, |view, cx| {
                        view.reconcile(cx);
                        if !had_accounts || !view.pull_list_accounts().is_empty() {
                            view.navigate(Route::Pulls(mode), cx);
                        }
                    });
                }),
            };
        }
        Self::account_destination(entity, account, route)
    }

    pub(crate) fn organization_links(
        &self,
        entity: Entity<Self>,
        cx: &App,
    ) -> Vec<(String, String, crate::shell::navigation::SidebarLink)> {
        Settings::global(cx)
            .config
            .github
            .accounts
            .iter()
            .filter_map(|account| {
                let scope = AccountScope::from_account(account).ok()?;
                let target_scope = scope.clone();
                let destination =
                    Self::account_destination(entity.clone(), Some(scope), Route::Repositories);
                let view = entity.clone();
                let link = crate::shell::navigation::SidebarLink {
                    destination,
                    on_open: std::rc::Rc::new(move |cx| {
                        let current = view.read(cx);
                        if let Some(activity) = open_activity_for_account(
                            current.account.as_ref(),
                            &current.route,
                            Some(&target_scope),
                            &Route::Repositories,
                        ) {
                            Self::record_open(activity, cx);
                        }
                    }),
                };
                Some((account.org.clone(), account.username.clone(), link))
            })
            .collect()
    }

    fn account_destination(
        entity: Entity<Self>,
        account: Option<AccountScope>,
        route: Route,
    ) -> crate::shell::navigation::Destination {
        let available_account = account.clone();
        let label = route_tab_label(&route, account.as_ref());
        crate::shell::navigation::Destination {
            key: format!("github:{account:?}:{}", route.key()),
            label,
            section: Some(crate::app::Section::GitHub),
            badge: None,
            available: std::rc::Rc::new(move |cx| Self::account_available(&available_account, cx)),
            close: std::rc::Rc::new(|_| {}),
            restore: std::rc::Rc::new(move |window, cx| {
                let _ = window;
                entity.update(cx, |view, cx| {
                    if !Self::account_available(&account, cx) {
                        view.reconcile(cx);
                        return;
                    }
                    if view.account != account {
                        view.change_account(account.clone(), cx);
                    }
                    view.navigate(route.clone(), cx);
                });
            }),
        }
    }
}

impl GitHubView {
    fn mode_badge_summary(
        &self,
        mode: PrMode,
        cx: &App,
    ) -> Option<crate::shell::navigation::Badge> {
        let interval = Settings::global(cx)
            .config
            .pr
            .refresh_interval
            .clamp(1.0, 1440.0)
            * 60.0;
        if let Some(info) = self
            .prefetch
            .as_ref()
            .and_then(|prefetch| prefetch.read(cx).mode_badge(mode))
        {
            let now_ms = jiff::Timestamp::now().as_millisecond();
            let elapsed = (now_ms.saturating_sub(info.fetched_at_ms).max(0) as f64) / 1000.0;
            let elapsed_mins = (elapsed / 60.0).floor() as u64;
            let remaining_mins = ((interval - elapsed).max(0.0) / 60.0).ceil() as u64;
            let updated = if elapsed_mins == 0 {
                "Updated just now".to_string()
            } else {
                format!("Updated {elapsed_mins}m ago")
            };
            return Some(crate::shell::navigation::Badge {
                count: info.count,
                unseen: info.unseen,
                progress: Some((elapsed / interval * 100.0).clamp(0.0, 100.0) as f32),
                tooltip: format!("{updated} · Next in {remaining_mins}m"),
            });
        }
        self.mode_badges.get(mode.key()).map(|(count, at)| {
            let elapsed = at.elapsed().as_secs_f64();
            let elapsed_mins = (elapsed / 60.0).floor() as u64;
            let remaining_mins = ((interval - elapsed).max(0.0) / 60.0).ceil() as u64;
            let updated = if elapsed_mins == 0 {
                "Updated just now".to_string()
            } else {
                format!("Updated {elapsed_mins}m ago")
            };
            crate::shell::navigation::Badge {
                count: *count,
                unseen: 0,
                progress: Some((elapsed / interval * 100.0).clamp(0.0, 100.0) as f32),
                tooltip: format!("{updated} · Next in {remaining_mins}m"),
            }
        })
    }

    pub(crate) fn sidebar(
        &self,
        entity: Entity<Self>,
        cx: &App,
    ) -> Vec<crate::shell::navigation::SidebarLink> {
        let had_accounts = !Self::configured_accounts_from_settings(cx).is_empty();
        crate::github_prefetch::SIDEBAR_PR_MODES
            .into_iter()
            .map(|mode| {
                let restore_entity = entity.clone();
                let open_entity = entity.clone();
                let mut d = crate::shell::navigation::Destination::section(Some(
                    crate::app::Section::GitHub,
                ));
                d.key = format!("github:pulls:{}", mode.key());
                d.label = mode.label().into();
                d.available = std::rc::Rc::new(move |cx| {
                    !had_accounts || !Self::configured_accounts_from_settings(cx).is_empty()
                });
                d.badge = self.mode_badge_summary(mode, cx);
                d.restore = std::rc::Rc::new(move |_, cx| {
                    restore_entity.update(cx, |view, cx| {
                        view.reconcile(cx);
                        if !had_accounts || !view.pull_list_accounts().is_empty() {
                            view.navigate(Route::Pulls(mode), cx);
                        }
                    })
                });
                crate::shell::navigation::SidebarLink {
                    destination: d,
                    on_open: std::rc::Rc::new(move |cx| {
                        Self::record_pr_list_open(mode, cx);
                        open_entity.update(cx, |view, cx| view.mark_pr_mode_seen(mode, cx));
                    }),
                }
            })
            .collect()
    }
}

/// Deterministic per-route tab label matching Electron's `appContentViewLabels.ts`
/// so global tabs render meaningful titles before remote data finishes loading.
pub(crate) fn route_tab_label(route: &Route, account: Option<&AccountScope>) -> String {
    let org = account.map(AccountScope::organization).unwrap_or("GitHub");
    match route {
        Route::Pulls(mode) => mode.label().into(),
        Route::Repositories => format!("{org} Repositories"),
        Route::Organization => format!("{org} Overview"),
        Route::Members => format!("{org} Members"),
        Route::Teams => format!("{org} Teams"),
        Route::Team(slug) => format!("{org} · {slug}"),
        Route::User(login, _) => format!("{org} · {login}"),
        Route::Repository(repo, tab) => {
            let name = repo.name();
            match tab {
                RepoTab::Overview => name.to_string(),
                RepoTab::Commits => format!("{name} Commits"),
                RepoTab::Issues => format!("{name} Issues"),
                RepoTab::ClosedIssues => format!("{name} Closed Issues"),
                RepoTab::Pulls => format!("{name} PRs"),
                RepoTab::ClosedPulls => format!("{name} Closed PRs"),
            }
        }
        Route::Commit(repo, sha) => {
            let short = sha.get(..7).unwrap_or(sha);
            format!("{} · {short}", repo.name())
        }
        Route::Issue(repo, number) => format!("{} · #{number}", repo.name()),
        Route::Pull(pull, tab) => {
            let base = format!("#{} {}", pull.number, pull.repository.name());
            match tab {
                PullTab::Conversation => base,
                PullTab::Commits => format!("{base} · Commits"),
                PullTab::Checks => format!("{base} · Checks"),
                PullTab::Files => format!("{base} · Files"),
                PullTab::AiReviews => format!("{base} · AI Reviews"),
                PullTab::Reviews => format!("{base} · Reviews"),
                PullTab::Threads => format!("{base} · Threads"),
                PullTab::History => format!("{base} · History"),
            }
        }
        Route::Thread(thread) => {
            let pull = thread.0.pull();
            format!("#{} {} · Thread", pull.number, pull.repository.name())
        }
    }
}
