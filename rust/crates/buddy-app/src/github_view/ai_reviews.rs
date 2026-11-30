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

/// The Conversation banner's read: under way, done (`None` without a run),
/// or stopped before it found one (see [`BannerRead::Unconfirmed`]).
#[derive(Clone)]
pub(crate) enum Slot {
    Loading,
    Ready(Option<Result<Box<Banner>, String>>),
    Unconfirmed,
}

/// What a banner read found.
pub(crate) enum BannerRead {
    /// The PR has no saved run.
    None,
    Found(Box<Banner>),
    /// B2: the reader reached its request bound before finding a run for
    /// this PR; `resume` is where the next read continues.
    Unconfirmed {
        resume: String,
    },
    Failed(String),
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
            at.to_zoned(zone.clone())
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

/// The Conversation banner for `pull` at `head`: the PR's runs, then, if
/// the newest completed run recorded thread counts, the PR's own.
///
/// Invariant B2: the banner reads with the tab's reader and page size
/// ([`LIMIT`]), so other repositories' runs of the same PR number never cost
/// it more requests than they cost the tab. If the reader stops truncated
/// before finding a run of this PR, the banner says it could not confirm the
/// last review and offers Retry, never nothing. A retry or a Refresh reads
/// the newest pages again (a run saved since is found) and, if that stops
/// before a run too, continues from `resume`, where the last read stopped,
/// so each read goes further and none repeats the same miss.
pub(super) async fn banner(
    source: &dyn Source,
    client: &GitHubClient,
    pull: &PullRef,
    head: &str,
    force: bool,
    resume: Option<String>,
) -> BannerRead {
    let first = match read_runs(source, pull, LIMIT).await {
        Ok(runs) => runs,
        Err(error) => return BannerRead::Failed(error),
    };
    let runs = match (first.rows.is_empty() && first.truncated, resume) {
        (true, Some(resume)) => match read_runs_from(source, pull, LIMIT, Some(resume)).await {
            Ok(runs) => runs,
            Err(error) => return BannerRead::Failed(error),
        },
        _ => first,
    };
    if runs.rows.is_empty() {
        return match runs.resume {
            Some(resume) => BannerRead::Unconfirmed { resume },
            None => BannerRead::None,
        };
    }
    let threads = if reviewed(&runs.rows).is_some_and(|run| run.reviewed_thread_stats.is_some()) {
        thread_counts(client, pull, force).await.ok()
    } else {
        None
    };
    match Banner::new(&runs.rows, head, threads) {
        Some(banner) => BannerRead::Found(Box::new(banner)),
        None => BannerRead::None,
    }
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

    /// Drop the Conversation banner and any read of it, so a read begun for
    /// another account, route or page read is never shown.
    pub(super) fn invalidate_banner(&mut self) {
        self.banner_generation = self.banner_generation.wrapping_add(1);
        if let Some(abort) = self.banner_abort.take() {
            abort.abort();
        }
        self.last_review = None;
    }

    /// Invariant B1: whenever a PR's Conversation tab is shown with loaded
    /// data and there is no banner state for the current generation (every
    /// account, route, page-read and view change clears it), a banner read
    /// is scheduled. Called after every page read and on activation, so
    /// retained data shown again gets its banner back; a banner loading or
    /// read under the current generation is kept, and Load more keeps it.
    pub(super) fn ensure_banner(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.active
            && !self.loading
            && self.last_review.is_none()
            && matches!(self.route, Route::Pull(_, PullTab::Conversation))
            && self.data.as_ref().is_some_and(|data| data.pull.is_some())
        {
            self.begin_banner(force, cx);
        }
    }

    /// Read the shown Conversation's banner on its own (see [`Self::ensure_banner`]).
    fn begin_banner(&mut self, force: bool, cx: &mut Context<Self>) {
        let (Route::Pull(pull, PullTab::Conversation), Some(account)) =
            (self.route.clone(), self.account.clone())
        else {
            return;
        };
        let Some(head) = self
            .data
            .as_ref()
            .and_then(|data| data.pull.as_ref())
            .map(|summary| summary.head_sha.clone())
        else {
            return;
        };
        if !cx.has_global::<crate::runtime::Runtime>() {
            return;
        }
        self.invalidate_banner();
        let generation = self.banner_generation;
        let key = format!("{}:{}", account.key(), pull.key());
        let resume = self
            .banner_resume
            .as_ref()
            .filter(|(saved, _)| *saved == key)
            .map(|(_, resume)| resume.clone());
        let client = self.clients.for_account(account);
        let source = self.reviews.clone();
        let (abort, registration) = futures::future::AbortHandle::new_pair();
        self.banner_abort = Some(abort);
        self.last_review = Some(Slot::Loading);
        let rx = crate::runtime::Runtime::global(cx).spawn(futures::future::Abortable::new(
            async move { banner(source.as_ref(), &client, &pull, &head, force, resume).await },
            registration,
        ));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(result)) = rx.await {
                this.update(cx, |this, cx| {
                    this.receive_banner(generation, &key, result);
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// A banner read's result, shown only if nothing changed since it began.
    /// `key` names the account and PR it was read for, under which a
    /// truncated read's resume point is kept (B2).
    pub(super) fn receive_banner(&mut self, generation: u64, key: &str, read: BannerRead) {
        if generation != self.banner_generation {
            return;
        }
        self.banner_abort = None;
        if !matches!(read, BannerRead::Unconfirmed { .. }) {
            self.banner_resume = None;
        }
        self.last_review = Some(match read {
            BannerRead::None => Slot::Ready(None),
            BannerRead::Found(banner) => Slot::Ready(Some(Ok(banner))),
            BannerRead::Failed(error) => Slot::Ready(Some(Err(error))),
            BannerRead::Unconfirmed { resume } => {
                self.banner_resume = Some((key.to_string(), resume));
                Slot::Unconfirmed
            }
        });
    }

    /// B2's Retry: read the banner again, continuing where the last stopped.
    fn retry_banner(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.invalidate_banner();
        self.ensure_banner(true, cx);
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

    /// The AI Reviews tab, or the Conversation tab's banner, if shown.
    pub(super) fn ai_reviews(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let data = self.data.as_ref()?;
        let pull = self.current_pull()?.clone();
        if let Some(runs) = &data.ai_reviews {
            return Some(self.runs_section(&pull, runs, cx));
        }
        if !matches!(self.route, Route::Pull(_, PullTab::Conversation)) {
            return None;
        }
        match self.last_review.as_ref()? {
            Slot::Loading => Some(
                div()
                    .id("github-last-ai-review")
                    .text_color(cx.theme().muted_foreground)
                    .child("Loading the last AI review…")
                    .into_any_element(),
            ),
            Slot::Ready(None) => None,
            Slot::Ready(Some(banner)) => Some(self.banner_section(&pull, banner, cx)),
            Slot::Unconfirmed => Some(
                h_flex()
                    .id("github-last-ai-review")
                    .flex_wrap()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .text_color(cx.theme().muted_foreground)
                            .whitespace_normal()
                            .child("Could not confirm the last AI review: other pull requests' saved runs came first. Retry to read further."),
                    )
                    .child(
                        Button::new("github-last-ai-review-retry")
                            .label("Retry")
                            .disabled(self.loading)
                            .on_click(cx.listener(|this, _, _, cx| this.retry_banner(cx))),
                    )
                    .into_any_element(),
            ),
        }
    }

    fn runs_section(
        &self,
        pull: &PullRef,
        runs: &Result<Runs, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let border = cx.theme().border;
        let runs = match runs {
            Ok(runs) => runs,
            Err(error) => {
                return v_flex()
                    .id("github-ai-reviews")
                    .gap_2()
                    .child(div().text_size(zpx(16.0)).child("AI Reviews"))
                    .child(div().whitespace_normal().child(format!(
                        "AI reviews could not be read: {error}. Refresh to retry."
                    )))
                    .into_any_element();
            }
        };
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
        } else {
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
        banner: &Result<Box<Banner>, String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let banner = match banner {
            Ok(banner) => banner,
            Err(error) => {
                return div()
                    .id("github-last-ai-review")
                    .text_color(muted)
                    .whitespace_normal()
                    .child(format!("The last AI review could not be read: {error}."))
                    .into_any_element();
            }
        };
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
