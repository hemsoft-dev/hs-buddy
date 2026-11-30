//! Electron's per-PR AI Reviews tab (PRReviewsPanel.tsx) and the "Last AI
//! review" banner of its PR conversation (PRThreadsPanel.tsx and
//! usePRThreadsPanel.ts).
//!
//! The runs are Convex's `prReviewRuns` rows for one PR, read through the
//! bounded `copilotNative:listReviews` query as part of the PR page's read,
//! so a read started for another account, PR or tab is dropped with it.
//! Opening, publishing and re-reviewing hand the run to the Copilot view's
//! saved result and review preparation; nothing here writes.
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

use super::{GitHubEvent, GitHubView};
use crate::zoom::zpx;

/// PRReviewsPanel.tsx: `usePRReviewRunsByPR(owner, repo, pr.id, 25)`.
pub(super) const LIMIT: u8 = 25;
/// As the PR review capture and Address Unresolved Comments: more review
/// threads than this is not a list that loaded consistently.
const MAX_THREADS: usize = 1000;

type Reading<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where a PR's review runs are read. Convex in the app; tests supply theirs.
pub(crate) trait Source: Send + Sync {
    /// The PR's newest `limit` runs. The error is shown as it is.
    fn runs<'a>(&'a self, pull: &'a PullRef, limit: u8) -> Reading<'a, Result<Runs, String>>;
}

/// The deployment the app's saved results live in.
#[cfg(not(test))]
struct Convex;
#[cfg(not(test))]
impl Source for Convex {
    fn runs<'a>(&'a self, pull: &'a PullRef, limit: u8) -> Reading<'a, Result<Runs, String>> {
        Box::pin(async move {
            let backend = buddy_core::copilot_backend::CopilotBackend::new(
                &buddy_core::convex_data::convex_url(),
            )
            .map_err(|error| error.to_string())?;
            let page = backend
                .reviews(pull, limit)
                .await
                .map_err(|error| error.to_string())?;
            Ok(Runs::newest(page.rows, page.skipped, limit))
        })
    }
}

/// Tests start with no runs and never reach a deployment.
#[cfg(test)]
pub(crate) struct NoRuns;
#[cfg(test)]
impl Source for NoRuns {
    fn runs<'a>(&'a self, _: &'a PullRef, _: u8) -> Reading<'a, Result<Runs, String>> {
        Box::pin(async { Ok(Runs::default()) })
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
    /// Rows the query returned that did not validate.
    pub skipped: usize,
}
impl Runs {
    /// The newest `limit` rows, newest first, whatever order they came in.
    pub(crate) fn newest(mut rows: Vec<ReviewSummary>, skipped: usize, limit: u8) -> Self {
        rows.sort_by(|a, b| b.created_at.total_cmp(&a.created_at));
        rows.truncate(limit.into());
        Self { rows, skipped }
    }
    fn latest(&self) -> Option<&ReviewSummary> {
        self.rows.first()
    }
}

/// The PR's review threads now: Electron's `activeThreads.length` and
/// `outdatedThreads.length`, outdated counted resolved or not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ThreadCounts {
    pub unresolved: u32,
    pub outdated: u32,
}

/// The Conversation tab's banner: the newest run and whether it is stale.
#[derive(Clone)]
pub(crate) struct Banner {
    pub latest: ReviewSummary,
    pub refresh: bool,
    /// The run recorded thread counts, but the PR's could not be read, so
    /// only the head was compared.
    pub threads_unchecked: bool,
}
impl Banner {
    pub(crate) fn new(latest: ReviewSummary, head: &str, threads: Option<ThreadCounts>) -> Self {
        Self {
            refresh: needs_refresh(&latest, head, threads),
            threads_unchecked: latest.reviewed_thread_stats.is_some() && threads.is_none(),
            latest,
        }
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

/// prReviewEvents.ts `buildReReviewPrompt`, with the PR's address as
/// Electron's `pr.url`.
pub(crate) fn re_review_prompt(pull: &PullRef, reviewed_head: Option<&str>) -> String {
    let url = pull.web_url();
    match reviewed_head {
        Some(head) => format!(
            "Please re-review {url}. Focus only on changes introduced after commit {head}. Prioritize unresolved or outdated review conversations and verify whether prior findings are addressed."
        ),
        None => format!(
            "Please do a targeted re-review on {url}. Focus on newly pushed commits and unresolved review conversations."
        ),
    }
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

/// The Conversation banner for `pull` at `head`: the newest run, then, if
/// it recorded thread counts, the PR's own. `None` without a run.
pub(super) async fn banner(
    source: &dyn Source,
    client: &GitHubClient,
    pull: &PullRef,
    head: &str,
    force: bool,
) -> Option<Result<Banner, String>> {
    let latest = match source.runs(pull, 1).await {
        Ok(runs) => runs.rows.into_iter().next()?,
        Err(error) => return Some(Err(error)),
    };
    let threads = if latest.reviewed_thread_stats.is_some() {
        thread_counts(client, pull, force).await.ok()
    } else {
        None
    };
    Some(Ok(Banner::new(latest, head, threads)))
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
            instructions: re_review_prompt(pull, reviewed_head),
        });
    }

    /// Electron's `copilot:open-result`, or its publish button: the saved
    /// result in Copilot, with its publication confirmation prepared.
    fn open_saved(&mut self, id: &str, publish: bool, cx: &mut Context<Self>) {
        cx.emit(GitHubEvent::OpenSavedResult {
            id: id.to_string(),
            publish,
        });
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
        data.last_review
            .as_ref()
            .map(|banner| self.banner_section(&pull, banner, cx))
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
                    latest.and_then(|run| run.reviewed_head_sha.clone()),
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
        banner: &Result<Banner, String>,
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
                    .child(self.re_review_button(
                        "github-last-ai-review-rereview",
                        "Re-review",
                        pull,
                        latest.reviewed_head_sha.clone(),
                        cx,
                    )),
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
