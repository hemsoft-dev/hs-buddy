//! Electron's per-PR AI Reviews tab (PRReviewsPanel.tsx) and the "Last AI
//! review" banner of its PR conversation (PRThreadsPanel.tsx and
//! usePRThreadsPanel.ts).
//!
//! The runs are Convex's `prReviewRuns` rows for one PR, read page by page
//! through `copilotNative:listReviewsForPr` (see [`read_runs`] for the
//! invariants the reader keeps).
//!
//! The AI Reviews tab's runs are read with the PR page. The Conversation
//! banner is read after the page is shown, in its own task under a
//! generation that every account, route or page read change advances, so a
//! slow review service never holds back the comments and a stale banner is
//! never shown. Opening, publishing and re-reviewing hand the run to the
//! Copilot view's saved result and review preparation; nothing here writes.
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use buddy_core::copilot_results::Status;
use buddy_core::copilot_results::summaries::ReviewSummary;
use buddy_core::github::{ApiRequest, GitHubClient, GitHubError, PullRef};
use gpui_kit::base::Disableable;
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::{
    AnyElement, Context, InteractiveElement as _, IntoElement, ParentElement, Styled, div,
};
use serde_json::json;

use super::{GitHubEvent, GitHubView, PullTab, Route};
use crate::zoom::zpx;

/// PRReviewsPanel.tsx: `usePRReviewRunsByPR(owner, repo, pr.id, 25)`.
pub(super) const LIMIT: u8 = 25;
/// As the PR review capture and Address Unresolved Comments: more review
/// threads than this is not a list that loaded consistently.
const MAX_THREADS: usize = 1000;

type Reading<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One page of a PR's review runs, as Convex's paginated query returns it.
pub(crate) type RunPage = buddy_core::copilot_results::summaries::Page<ReviewSummary>;

/// Where a PR's review runs are read. Convex in the app; tests supply theirs.
pub(crate) trait Source: Send + Sync {
    /// One page of at most `size` runs of `pull`, newest first, from
    /// `cursor` (`None` for the newest). The source matches the PR's owner
    /// and repository without regard to case. The error is shown as it is.
    fn page<'a>(
        &'a self,
        pull: &'a PullRef,
        cursor: Option<&'a str>,
        size: u8,
    ) -> Reading<'a, Result<RunPage, String>>;
}

/// The deployment the app's saved results live in.
#[cfg(not(test))]
struct Convex;
#[cfg(not(test))]
impl Source for Convex {
    fn page<'a>(
        &'a self,
        pull: &'a PullRef,
        cursor: Option<&'a str>,
        size: u8,
    ) -> Reading<'a, Result<RunPage, String>> {
        Box::pin(async move {
            let backend = buddy_core::copilot_backend::CopilotBackend::new(
                &buddy_core::convex_data::convex_url(),
            )
            .map_err(|error| error.to_string())?;
            backend
                .reviews(pull, cursor, size)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// Tests start with no runs and never reach a deployment.
#[cfg(test)]
pub(crate) struct NoRuns;
#[cfg(test)]
impl Source for NoRuns {
    fn page<'a>(
        &'a self,
        _: &'a PullRef,
        _: Option<&'a str>,
        _: u8,
    ) -> Reading<'a, Result<RunPage, String>> {
        Box::pin(async {
            Ok(RunPage {
                rows: Vec::new(),
                skipped: 0,
                is_done: true,
                continue_cursor: String::new(),
                split_cursor: None,
                split_status: None,
            })
        })
    }
}

pub(super) fn source() -> Arc<dyn Source> {
    #[cfg(test)]
    let source: Arc<dyn Source> = Arc::new(NoRuns);
    #[cfg(not(test))]
    let source: Arc<dyn Source> = Arc::new(Convex);
    source
}

/// A PR's review runs, newest first. No Debug: rows carry PR titles.
#[derive(Clone, Default)]
pub(crate) struct Runs {
    pub rows: Vec<ReviewSummary>,
    /// Runs that could not be shown: rows that did not validate, and rows
    /// too large to read within Convex's per-page read bound.
    pub skipped: usize,
    /// The reader stopped at its request bound with more runs to read.
    pub truncated: bool,
    /// Where a truncated read stopped, to continue from.
    pub resume: Option<String>,
}
impl Runs {
    /// The newest `limit` rows, newest first, whatever order they came in.
    pub(crate) fn newest(mut rows: Vec<ReviewSummary>, skipped: usize, limit: u8) -> Self {
        rows.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
        rows.truncate(limit.into());
        Self {
            rows,
            skipped,
            truncated: false,
            resume: None,
        }
    }
    fn latest(&self) -> Option<&ReviewSummary> {
        self.rows.first()
    }
    /// Whether the PR has no saved run at all: none read, none unreadable
    /// (they are counted instead), and nothing left unread. Only then does
    /// the tab say so and offer Start first review.
    pub(crate) fn recorded_none(&self) -> bool {
        self.rows.is_empty() && self.skipped == 0 && !self.truncated
    }
}

/// Invariant R7: the run a re-review is scoped from, and the one that can
/// make a PR "Up to date", is the newest *completed* run. Convex stores a
/// run's reviewed head when it is created (`pending`) and keeps it through
/// `running` and `failed`, so an unfinished or failed attempt says nothing
/// about what was reviewed. Without a completed run among `runs` (newest
/// first) the re-review is unscoped and the banner says Refresh needed.
/// Electron uses the newest run whatever its status.
pub(crate) fn reviewed(runs: &[ReviewSummary]) -> Option<&ReviewSummary> {
    runs.iter().find(|run| run.status == Status::Completed)
}

/// The PR's review threads now: Electron's `activeThreads.length` and
/// `outdatedThreads.length`, outdated counted resolved or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreadCounts {
    pub unresolved: u32,
    pub outdated: u32,
}

/// Invariant R1: the AI Reviews tab and the Conversation banner render one
/// review state per account, PR and generation, read by one reader
/// ([`read_reviews`]): the same runs, the same truncation and the same
/// resume point, so they cannot disagree about a PR's history.
#[derive(Clone)]
pub(crate) enum Slot {
    Loading,
    Ready(Box<Reviewed>),
    /// B2: the reader stopped at its request bound before finding a run of
    /// this PR. Both surfaces say so and offer Retry; neither says there are
    /// no runs.
    Unconfirmed,
    Failed(String),
}

/// A PR's runs, and on its Conversation tab the banner they give.
#[derive(Clone)]
pub(crate) struct Reviewed {
    pub runs: Runs,
    pub banner: Option<Banner>,
}

/// What one read of a PR's reviews found, and the point the next read
/// continues from (B2): kept per account and PR, replaced by each read.
pub(crate) enum ReviewRead {
    Found(Box<Reviewed>, Option<Resume>),
    Unconfirmed(Resume),
    Failed(String),
}

/// B2: where a read that stopped at its request bound left off, and the
/// runs it found past the newest pages. `cursor` is `None` once a later read
/// reached the end of the PR number's runs. No Debug: rows carry PR titles.
#[derive(Clone)]
pub(crate) struct Resume {
    pub cursor: Option<String>,
    pub rows: Vec<ReviewSummary>,
}

/// The Conversation tab's banner: the newest run, the newest completed run
/// (R7) and whether the review is stale.
#[derive(Clone)]
pub(crate) struct Banner {
    pub latest: ReviewSummary,
    pub reviewed: Option<ReviewSummary>,
    pub refresh: bool,
    /// The completed run recorded thread counts, but the PR's could not be
    /// read, so only the head was compared.
    pub threads_unchecked: bool,
}
impl Banner {
    /// The banner for `runs` (newest first), or `None` without a run.
    pub(crate) fn new(
        runs: &[ReviewSummary],
        head: &str,
        threads: Option<ThreadCounts>,
    ) -> Option<Self> {
        let latest = runs.first()?.clone();
        let reviewed = reviewed(runs).cloned();
        Some(Self {
            refresh: reviewed
                .as_ref()
                .is_none_or(|run| needs_refresh(run, head, threads)),
            threads_unchecked: reviewed
                .as_ref()
                .is_some_and(|run| run.reviewed_thread_stats.is_some())
                && threads.is_none(),
            latest,
            reviewed,
        })
    }
}

/// usePRThreadsPanel.ts: a review needs refreshing when its reviewed head
/// is known and differs from the PR's head, or it recorded thread counts and
/// the PR's unresolved or outdated count differs. `threads` is `None` when
/// they could not be read; then only the head decides.
pub(crate) fn needs_refresh(
    latest: &ReviewSummary,
    head: &str,
    threads: Option<ThreadCounts>,
) -> bool {
    let head_moved = latest
        .reviewed_head_sha
        .as_deref()
        .is_some_and(|reviewed| !head.is_empty() && reviewed != head);
    let threads_changed = match (latest.reviewed_thread_stats, threads) {
        (Some(recorded), Some(now)) => {
            recorded.unresolved != now.unresolved || recorded.outdated != now.outdated
        }
        _ => false,
    };
    head_moved || threads_changed
}

/// The run's status as Electron's pill shows it: the stored word.
pub(crate) fn status_word(status: Status) -> &'static str {
    match status {
        Status::Pending => "pending",
        Status::Running => "running",
        Status::Completed => "completed",
        Status::Failed => "failed",
        Status::Unknown => "unknown",
    }
}

/// Electron shows the first 12 characters of a reviewed head.
pub(crate) fn short_sha(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// `formatDateCompact` and the banner's `toLocaleString`: short month, day,
/// hour and minute (`Nov 30, 3:04 PM`) in `zone`, or Electron's `—`.
pub(crate) fn run_time(milliseconds: f64, zone: &jiff::tz::TimeZone) -> String {
    if !milliseconds.is_finite() {
        return "—".into();
    }
    jiff::Timestamp::from_millisecond(milliseconds as i64)
        .map(|at| {
            at.to_zoned_datetime(zone.clone())
                .strftime("%b %-d, %-I:%M %p")
                .to_string()
        })
        .unwrap_or_else(|_| "—".into())
}

/// One run's row as PRReviewsPanel.tsx lists it: status, run time and, when
/// recorded, the reviewed head's first 12 characters.
pub(crate) fn run_line(run: &ReviewSummary, zone: &jiff::tz::TimeZone) -> String {
    let mut line = vec![
        status_word(run.status).to_string(),
        run_time(run.created_at, zone),
    ];
    if let Some(sha) = &run.reviewed_head_sha {
        line.push(short_sha(sha).to_string());
    }
    line.join(" · ")
}

fn local_time(milliseconds: f64) -> String {
    run_time(milliseconds, &jiff::tz::TimeZone::system())
}

/// Requests one read of a PR's runs may make before it shows what it found.
const MAX_REQUESTS: usize = 64;

/// The newest `limit` runs of `pull`, newest first, read page by page.
///
/// Invariant S1: every run whose owner and repository equal the PR's without
/// regard to case is found, within the `limit` newest. The source reads by PR
/// number and matches owner and repository case-insensitively, so no owner
/// spelling (Electron saved the configured organization's verbatim) is left
/// out; pages are followed until `limit` runs are found or the runs end.
///
/// Invariant L1: the read always completes. A page Convex marks as split
/// required (its rows exceed the per-page read bound: runs keep their whole
/// prompt) is asked for again at half the size, down to one run; a single
/// run that still cannot be read is skipped and counted in
/// [`Runs::skipped`], and the read moves past it. It never fails the read.
/// After [`MAX_REQUESTS`] requests the runs found are shown as truncated.
/// Only a failed request is an error.
pub(crate) async fn read_runs(
    source: &dyn Source,
    pull: &PullRef,
    limit: u8,
) -> Result<Runs, String> {
    read_runs_from(source, pull, limit, None).await
}

/// [`read_runs`] from `start`, where an earlier truncated read stopped.
pub(crate) async fn read_runs_from(
    source: &dyn Source,
    pull: &PullRef,
    limit: u8,
    start: Option<String>,
) -> Result<Runs, String> {
    let mut rows: Vec<ReviewSummary> = Vec::new();
    let (mut cursor, mut size, mut skipped) = (start, limit, 0usize);
    let done = |rows: Vec<ReviewSummary>, skipped, resume: Option<String>| {
        let mut runs = Runs::newest(rows, skipped, limit);
        runs.truncated = resume.is_some();
        runs.resume = resume;
        Ok(runs)
    };
    for _ in 0..MAX_REQUESTS {
        let page = source.page(pull, cursor.as_deref(), size).await?;
        let moved = !page.continue_cursor.is_empty()
            && cursor.as_deref() != Some(page.continue_cursor.as_str());
        if !page.can_append() {
            if size > 1 {
                size = (size / 2).max(1);
                continue;
            }
            // One run is too large to read: count it and move past it.
            skipped += 1;
            if page.is_done || !moved {
                return done(rows, skipped, None);
            }
            cursor = Some(page.continue_cursor);
            continue;
        }
        skipped += page.skipped;
        for row in page.rows {
            if !rows.iter().any(|seen| seen.id == row.id) {
                rows.push(row);
            }
        }
        if rows.len() >= usize::from(limit) || page.is_done || !moved {
            return done(rows, skipped, None);
        }
        cursor = Some(page.continue_cursor);
        size = size.saturating_mul(2).clamp(1, limit);
    }
    done(rows, skipped, Some(cursor.unwrap_or_default()))
}

const THREAD_STATES: &str = "query NativeAiReviewThreads($owner:String!,$repo:String!,$number:Int!,$after:String) {repository(owner:$owner,name:$repo) {pullRequest(number:$number) {reviewThreads(first:100,after:$after) {pageInfo {hasNextPage endCursor} nodes {isResolved isOutdated}}}}}";

/// Every review thread's state, never a comment, to compare with the counts
/// the newest run recorded.
pub(crate) async fn thread_counts(
    client: &GitHubClient,
    pull: &PullRef,
    force: bool,
) -> Result<ThreadCounts, GitHubError> {
    let mut counts = ThreadCounts {
        unresolved: 0,
        outdated: 0,
    };
    let (mut after, mut seen) = (None::<String>, 0usize);
    loop {
        let variables = json!({"owner": pull.repository.owner(), "repo": pull.repository.name(), "number": pull.number, "after": after});
        let response = client
            .request(ApiRequest::graphql(THREAD_STATES, variables, false), force)
            .await?
            .value;
        let connection = response
            .body
            .pointer("/data/repository/pullRequest/reviewThreads")
            .filter(|value| !value.is_null())
            .ok_or(GitHubError::NotFound)?;
        let nodes = connection["nodes"]
            .as_array()
            .ok_or(GitHubError::InvalidData)?;
        for node in nodes {
            let resolved = node["isResolved"]
                .as_bool()
                .ok_or(GitHubError::InvalidData)?;
            let outdated = node["isOutdated"]
                .as_bool()
                .ok_or(GitHubError::InvalidData)?;
            counts.unresolved += u32::from(!resolved);
            counts.outdated += u32::from(outdated);
        }
        seen += nodes.len();
        if seen > MAX_THREADS {
            return Err(GitHubError::InvalidData);
        }
        if connection["pageInfo"]["hasNextPage"].as_bool() != Some(true) {
            return Ok(counts);
        }
        let next = connection["pageInfo"]["endCursor"]
            .as_str()
            .filter(|cursor| {
                !cursor.is_empty() && cursor.len() <= 1024 && !cursor.chars().any(char::is_control)
            })
            .ok_or(GitHubError::InvalidData)?;
        if nodes.is_empty() || after.as_deref() == Some(next) {
            return Err(GitHubError::InvalidData);
        }
        after = Some(next.to_string());
    }
}

/// The one read behind the AI Reviews tab and the Conversation banner (R1):
/// the PR's runs, then, for the banner, the PR's current head and, if the
/// newest completed run recorded thread counts, the PR's own.
///
/// Invariant B2: both surfaces read with the same reader and page size
/// ([`LIMIT`]). If it stops truncated before finding a run of this PR, the
/// state is [`Slot::Unconfirmed`] with Retry, never "no runs". A retry or a
/// Refresh reads the newest pages again (a run saved since is found) and, if
/// that stops before a run too, continues from `resume`, where the last read
/// stopped, so each read goes further and none repeats the same miss.
///
/// Invariant H1: the head the banner compares with is never older than the
/// banner read. It is read here, fresh, not taken from the page, which may
/// have been retained while the view was left and commits were pushed.
pub(super) async fn read_reviews(
    source: &dyn Source,
    client: &GitHubClient,
    pull: &PullRef,
    banner: bool,
    saved: Option<Resume>,
) -> ReviewRead {
    let first = match read_runs(source, pull, LIMIT).await {
        Ok(runs) => runs,
        Err(error) => return ReviewRead::Failed(error),
    };
    // B2: a read stopped at the request bound, whatever it found, continues
    // from the saved point, and shows the merge of what every read found.
    let (mut runs, resume) = match (first.resume.clone(), saved) {
        // The newest pages reached the end: they hold the whole history.
        (None, _) => (first, None),
        // The first stop: it is the point the next read continues from.
        (Some(stop), None) => {
            let resume = Resume {
                cursor: Some(stop),
                rows: Vec::new(),
            };
            (first, Some(resume))
        }
        (Some(_), Some(saved)) => {
            let (cursor, more, skipped) = match saved.cursor {
                Some(cursor) => match read_runs_from(source, pull, LIMIT, Some(cursor)).await {
                    Ok(more) => (more.resume, more.rows, more.skipped),
                    Err(error) => return ReviewRead::Failed(error),
                },
                None => (None, Vec::new(), 0),
            };
            let mut beyond = saved.rows;
            for row in more {
                if !beyond.iter().any(|seen| seen.id == row.id) {
                    beyond.push(row);
                }
            }
            let mut rows = first.rows;
            for row in &beyond {
                if !rows.iter().any(|seen| seen.id == row.id) {
                    rows.push(row.clone());
                }
            }
            let mut merged = Runs::newest(rows, first.skipped + skipped, LIMIT);
            merged.truncated = cursor.is_some();
            merged.resume = cursor.clone();
            (
                merged,
                Some(Resume {
                    cursor,
                    rows: beyond,
                }),
            )
        }
    };
    runs.truncated = runs.resume.is_some();
    if runs.rows.is_empty()
        && let Some(resume) = resume.clone().filter(|resume| resume.cursor.is_some())
    {
        return ReviewRead::Unconfirmed(resume);
    }
    let banner = if banner && !runs.rows.is_empty() {
        let head = match client.pull(pull, true).await {
            Ok(summary) => summary.head_sha,
            Err(error) => {
                return ReviewRead::Failed(format!(
                    "the pull request's current head could not be read ({error})"
                ));
            }
        };
        // Like the head, the thread states are read fresh: a cached response
        // could hide threads opened or resolved since.
        let threads = if reviewed(&runs.rows).is_some_and(|run| run.reviewed_thread_stats.is_some())
        {
            thread_counts(client, pull, true).await.ok()
        } else {
            None
        };
        Banner::new(&runs.rows, &head, threads)
    } else {
        None
    };
    ReviewRead::Found(Box::new(Reviewed { runs, banner }), resume)
}

impl GitHubView {
    /// Whether the PR page's assistant hand-offs are held back, as its
    /// "Review with Buddy assistant…" is.
    fn handoff_disabled(&self) -> bool {
        self.write_busy || self.must_reload || self.loading || self.pending.is_some()
    }

    /// Electron's Re-review: the PR's review preparation, as this account,
    /// with Electron's prompt scoped to commits after `reviewed_head`.
    pub(super) fn re_review(
        &mut self,
        pull: &PullRef,
        reviewed_head: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        if self.handoff_disabled() || self.current_pull() != Some(pull) {
            return;
        }
        let Some(account) = self.account.clone() else {
            return;
        };
        cx.emit(GitHubEvent::PrepareAssistantReReview {
            client: self.clients.for_account(account),
            pull: pull.clone(),
            reviewed_head: reviewed_head.map(str::to_string),
        });
    }

    /// Electron's `copilot:open-result`, or its publish button: the saved
    /// result in Copilot; for publishing, with the PR the run was listed
    /// under, so the confirmation is prepared only for a result of that PR.
    fn open_saved(&mut self, id: &str, publish: bool, cx: &mut Context<Self>) {
        let Some(pull) = self.current_pull().cloned() else {
            return;
        };
        cx.emit(GitHubEvent::OpenSavedResult {
            id: id.to_string(),
            publish: publish.then_some(pull),
        });
    }

    /// Drop the review state and any read of it, so a read begun for another
    /// account, route or page read is never shown.
    pub(super) fn invalidate_reviews(&mut self) {
        self.review_generation = self.review_generation.wrapping_add(1);
        if let Some(abort) = self.review_read_abort.take() {
            abort.abort();
        }
        self.review_state = None;
    }

    /// Invariant B1: whenever a PR's Conversation or AI Reviews tab is shown
    /// with loaded data and there is no review state for the current
    /// generation (every account, route, page-read and view change clears
    /// it), a review read is scheduled. Called after every page read and on
    /// activation, so retained data shown again gets its state back, read
    /// again (H1); a state loading or read under the current generation is
    /// kept, and Load more keeps it.
    pub(super) fn ensure_reviews(&mut self, cx: &mut Context<Self>) {
        if self.active
            && !self.loading
            && self.review_state.is_none()
            && matches!(
                self.route,
                Route::Pull(_, PullTab::Conversation | PullTab::AiReviews)
            )
            && self.data.as_ref().is_some_and(|data| data.pull.is_some())
        {
            self.begin_reviews(cx);
        }
    }

    /// Read the shown PR's reviews on their own (see [`Self::ensure_reviews`]).
    fn begin_reviews(&mut self, cx: &mut Context<Self>) {
        let (Route::Pull(pull, tab), Some(account)) = (self.route.clone(), self.account.clone())
        else {
            return;
        };
        if !cx.has_global::<crate::runtime::Runtime>() {
            return;
        }
        self.invalidate_reviews();
        let generation = self.review_generation;
        let key = format!("{}:{}", account.key(), pull.key());
        let resume = self
            .review_resume
            .as_ref()
            .filter(|(saved, _)| *saved == key)
            .map(|(_, resume)| resume.clone());
        let client = self.clients.for_account(account);
        let source = self.reviews.clone();
        let banner = tab == PullTab::Conversation;
        let (abort, registration) = futures::future::AbortHandle::new_pair();
        self.review_read_abort = Some(abort);
        self.review_state = Some(Slot::Loading);
        let rx = crate::runtime::Runtime::global(cx).spawn(futures::future::Abortable::new(
            async move { read_reviews(source.as_ref(), &client, &pull, banner, resume).await },
            registration,
        ));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(read)) = rx.await {
                this.update(cx, |this, cx| {
                    this.receive_reviews(generation, &key, read);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// A review read's result, shown only if nothing changed since it began.
    /// `key` names the account and PR it was read for, under which a
    /// truncated read's resume point is kept (B2).
    pub(super) fn receive_reviews(&mut self, generation: u64, key: &str, read: ReviewRead) {
        if generation != self.review_generation {
            return;
        }
        self.review_read_abort = None;
        // B2: each read's resume point (with the runs it found past the
        // newest pages) replaces the last, so Refresh, Retry and the other
        // surface's next read (R1) continue from it. A read whose newest
        // pages held the whole history clears it; a failed read keeps it.
        self.review_state = Some(match read {
            ReviewRead::Found(reviewed, resume) => {
                self.review_resume = resume.map(|resume| (key.to_string(), resume));
                Slot::Ready(reviewed)
            }
            ReviewRead::Failed(error) => Slot::Failed(error),
            ReviewRead::Unconfirmed(resume) => {
                self.review_resume = Some((key.to_string(), resume));
                Slot::Unconfirmed
            }
        });
    }

    /// B2's Retry: read again, continuing where the last read stopped.
    fn retry_reviews(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.invalidate_reviews();
        self.ensure_reviews(cx);
    }

    fn retry_button(&self, id: &'static str, cx: &mut Context<Self>) -> Button {
        Button::new(id)
            .label("Retry")
            .disabled(self.loading)
            .on_click(cx.listener(|this, _, _, cx| this.retry_reviews(cx)))
    }

    fn re_review_button(
        &self,
        id: &'static str,
        label: &'static str,
        pull: &PullRef,
        reviewed_head: Option<String>,
        cx: &mut Context<Self>,
    ) -> Button {
        let pull = pull.clone();
        Button::new(id)
            .label(label)
            .disabled(self.handoff_disabled() || self.account.is_none())
            .on_click(cx.listener(move |this, _, _, cx| {
                this.re_review(&pull, reviewed_head.as_deref(), cx)
            }))
    }

    /// The AI Reviews tab, or the Conversation tab's banner, from the one
    /// review state they share (R1).
    pub(super) fn ai_reviews(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.data.as_ref()?.pull.as_ref()?;
        let pull = self.current_pull()?.clone();
        let tab = match self.route {
            Route::Pull(_, PullTab::AiReviews) => true,
            Route::Pull(_, PullTab::Conversation) => false,
            _ => return None,
        };
        let muted = cx.theme().muted_foreground;
        let (id, retry): (&'static str, &'static str) = if tab {
            ("github-ai-reviews", "github-ai-reviews-retry")
        } else {
            ("github-last-ai-review", "github-last-ai-review-retry")
        };
        let note = |text: String, retry: Option<Button>| {
            h_flex()
                .id(id)
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(div().text_color(muted).whitespace_normal().child(text))
                .children(retry)
                .into_any_element()
        };
        match self.review_state.as_ref()? {
            Slot::Loading => Some(note(
                if tab {
                    "Loading AI reviews…"
                } else {
                    "Loading the last AI review…"
                }
                .into(),
                None,
            )),
            Slot::Unconfirmed => Some(note(
                if tab {
                    "Could not confirm this pull request's AI reviews: other pull requests' saved runs came first. Retry to read further."
                } else {
                    "Could not confirm the last AI review: other pull requests' saved runs came first. Retry to read further."
                }
                .into(),
                Some(self.retry_button(retry, cx)),
            )),
            Slot::Failed(error) => Some(note(
                if tab {
                    format!("AI reviews could not be read: {error}.")
                } else {
                    format!("The last AI review could not be read: {error}.")
                },
                Some(self.retry_button(retry, cx)),
            )),
            Slot::Ready(reviewed) if tab => Some(self.runs_section(&pull, &reviewed.runs, cx)),
            Slot::Ready(reviewed) => reviewed
                .banner
                .as_ref()
                .map(|banner| self.banner_section(&pull, banner, cx)),
        }
    }

    fn runs_section(&self, pull: &PullRef, runs: &Runs, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let latest = runs.latest();
        let mut section = v_flex().id("github-ai-reviews").gap_2().child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(div().text_size(zpx(16.0)).child("AI Reviews"))
                .child(self.re_review_button(
                    "github-ai-reviews-rereview",
                    "Re-review",
                    pull,
                    // R7: scoped from the newest completed run only.
                    reviewed(&runs.rows).and_then(|run| run.reviewed_head_sha.clone()),
                    cx,
                )),
        );
        if let Some(latest) = latest {
            section = section.child(
                v_flex()
                    .id("github-ai-reviews-latest")
                    .gap_1()
                    .p_2()
                    .border_1()
                    .border_color(border)
                    .child(format!("Latest {}", status_word(latest.status)))
                    .child(format!(
                        "Reviewed SHA {}",
                        latest
                            .reviewed_head_sha
                            .as_deref()
                            .map(short_sha)
                            .unwrap_or("unknown")
                    ))
                    .child(format!("Run time {}", local_time(latest.created_at))),
            );
        } else if runs.recorded_none() {
            section = section
                .child("No AI reviews recorded for this PR yet.")
                .child(self.re_review_button(
                    "github-ai-reviews-first",
                    "Start first review",
                    pull,
                    None,
                    cx,
                ));
        }
        let zone = jiff::tz::TimeZone::system();
        for (index, run) in runs.rows.iter().enumerate() {
            let result = run.result_id.clone();
            let mut actions = h_flex().gap_2();
            if run.status == Status::Completed {
                let result = result.clone();
                actions = actions.child(
                    Button::new(("github-ai-review-publish", index))
                        .label("Publish to PR…")
                        .tooltip("Publish review as PR comment")
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.open_saved(&result, true, cx)),
                        ),
                );
            }
            actions = actions.child(
                Button::new(("github-ai-review-open", index))
                    .label("Open review result")
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.open_saved(&result, false, cx)),
                    ),
            );
            section = section.child(
                h_flex()
                    .id(("github-ai-review-run", index))
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .child(run_line(run, &zone))
                    .child(actions),
            );
        }
        if runs.truncated {
            section = section.child(
                div()
                    .text_color(muted)
                    .child("Older saved review runs may be missing. Refresh to read them again."),
            );
        }
        if runs.skipped > 0 {
            section = section.child(div().text_color(muted).child(format!(
                "{} saved review runs could not be shown.",
                runs.skipped
            )));
        }
        section.into_any_element()
    }

    fn banner_section(
        &self,
        pull: &PullRef,
        banner: &Banner,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let latest = &banner.latest;
        let result = latest.result_id.clone();
        let mut section = v_flex()
            .id("github-last-ai-review")
            .gap_2()
            .p_2()
            .border_1()
            .border_color(if banner.refresh {
                theme.warning
            } else {
                border
            })
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(format!("Last AI review {}", local_time(latest.created_at)))
                    .child(
                        latest
                            .reviewed_head_sha
                            .as_deref()
                            .map(short_sha)
                            .unwrap_or("unknown sha")
                            .to_string(),
                    )
                    // R7: an unfinished or failed newest run says so.
                    .children(
                        (latest.status != Status::Completed)
                            .then(|| status_word(latest.status).to_string()),
                    )
                    .child(if banner.refresh {
                        "Refresh needed"
                    } else {
                        "Up to date"
                    }),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("github-last-ai-review-open")
                            .label("Open review")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.open_saved(&result, false, cx)
                            })),
                    )
                    .child(
                        self.re_review_button(
                            "github-last-ai-review-rereview",
                            "Re-review",
                            pull,
                            // R7: scoped from the newest completed run only.
                            banner
                                .reviewed
                                .as_ref()
                                .and_then(|run| run.reviewed_head_sha.clone()),
                            cx,
                        ),
                    ),
            );
        if banner.threads_unchecked {
            section = section.child(div().text_color(muted).child(
                "The PR's review threads could not be read, so only the reviewed head was compared.",
            ));
        }
        section.into_any_element()
    }
}

#[cfg(test)]
#[path = "ai_reviews_tests.rs"]
mod tests;
