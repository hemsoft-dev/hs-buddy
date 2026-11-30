use super::super::tests::{account, setup};
use super::super::{BTreeMap, GitHubClients, PullTab, Route};
use super::*;
use crate::runtime::Runtime;
use buddy_core::github::{AccountScope, ApiResponse, RepositoryRef, Transport};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Mutex;

const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";
const OLDER: &str = "1111111111111111111111111111111111111111";

fn pull(number: u64) -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), number).unwrap()
}

/// A saved run as `copilotNative:listReviews` returns it.
fn run(index: usize, created_at: f64, status: &str, head: Option<&str>, stats: Value) -> Value {
    json!({
        "_id": format!("run-{index}"), "resultId": format!("result-{index}"),
        "titlePreview": "Fixture review", "status": status, "reviewedHeadSha": head,
        "reviewedThreadStats": stats, "createdAt": created_at, "updatedAt": created_at,
    })
}

fn summary(value: Value) -> ReviewSummary {
    serde_json::from_value(value).unwrap()
}

/// The runs Convex holds, each under the exact (owner, repo, number) it was
/// saved with, as its case-sensitive `by_pr` index compares them, and every
/// read made.
struct Fixture {
    runs: Mutex<Vec<(String, String, u64, Value)>>,
    reads: Mutex<Vec<(String, String, u64, u8)>>,
    fail: bool,
    /// The read never finishes, as a stalled review service.
    stall: bool,
}
impl Fixture {
    /// Runs saved for `team/private` #7 in native's lowercase.
    fn new(runs: Vec<Value>) -> Arc<Self> {
        Self::saved(
            runs.into_iter()
                .map(|run| ("team", "private", 7, run))
                .collect(),
        )
    }
    fn saved(runs: Vec<(&str, &str, u64, Value)>) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::new(
                runs.into_iter()
                    .map(|(owner, repo, number, run)| (owner.into(), repo.into(), number, run))
                    .collect(),
            ),
            reads: Mutex::new(Vec::new()),
            fail: false,
            stall: false,
        })
    }
    fn reads(&self) -> Vec<(String, String, u64, u8)> {
        self.reads.lock().unwrap().clone()
    }
}
impl Source for Fixture {
    fn runs<'a>(
        &'a self,
        owner: &'a str,
        repo: &'a str,
        number: u64,
        limit: u8,
    ) -> Reading<'a, Result<Runs, String>> {
        Box::pin(async move {
            self.reads
                .lock()
                .unwrap()
                .push((owner.into(), repo.into(), number, limit));
            if self.stall {
                futures::future::pending::<()>().await;
            }
            if self.fail {
                return Err("Convex is unavailable".into());
            }
            let rows = self
                .runs
                .lock()
                .unwrap()
                .iter()
                .filter(|(o, r, n, _)| o == owner && r == repo && *n == number)
                .map(|(_, _, _, run)| summary(run.clone()))
                .collect();
            Ok(Runs::newest(rows, 0, limit))
        })
    }
}

/// GitHub for one PR at [`HEAD`] in `Team/Private` (GitHub's spelling),
/// with `threads` as (resolved, outdated) and one comment.
struct GitHub {
    threads: Vec<(bool, bool)>,
    queries: Mutex<Vec<String>>,
}

const COMMENT: &str = "Fixture conversation comment";
impl Transport for GitHub {
    fn request<'a>(
        &'a self,
        _: &'a AccountScope,
        request: ApiRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async move {
            let query = request
                .body
                .as_ref()
                .and_then(|body| body["query"].as_str())
                .unwrap_or("")
                .split('(')
                .next()
                .unwrap_or("")
                .to_string();
            self.queries.lock().unwrap().push(query.clone());
            let number = request
                .body
                .as_ref()
                .and_then(|body| body["variables"]["number"].as_u64())
                .unwrap_or(7);
            let body = if request.path != "/graphql" {
                return Ok(ApiResponse {
                    status: 404,
                    headers: BTreeMap::new(),
                    body: json!({"message":"Not Found"}),
                });
            } else if query.contains("NativeAiReviewThreads") {
                let nodes: Vec<Value> = self
                    .threads
                    .iter()
                    .map(
                        |(resolved, outdated)| json!({"isResolved":resolved,"isOutdated":outdated}),
                    )
                    .collect();
                json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                    "nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}})
            } else if query.contains("NativeAiReviewRepository") {
                json!({"data":{"repository":{"name":"Private","owner":{"login":"Team"}}}})
            } else if query.contains("NativePullComments") {
                json!({"data":{"repository":{"pullRequest":{"comments":{
                    "nodes":[{"id":"IC_fixture","body":COMMENT,"createdAt":"2026-10-15T12:00:00Z",
                        "updatedAt":"2026-10-15T12:00:00Z","url":"https://github.com/team/private/pull/7#issuecomment-1",
                        "diffHunk":null,"author":{"login":"fixture-author"},"reactionGroups":[]}],
                    "pageInfo":{"hasNextPage":false,"endCursor":null}}}}}})
            } else {
                json!({"data":{"repository":{"pullRequest":{
                    "number":number,"title":"Fixture review","state":"OPEN","body":"",
                    "createdAt":"2026-10-15T12:00:00Z","updatedAt":"2026-10-15T12:00:00Z",
                    "mergedAt":null,"headRefName":"feature","baseRefName":"main",
                    "headRefOid":HEAD,"changedFiles":1,"isDraft":false,"reviewDecision":null,
                    "author":{"login":"fixture-author"},
                    "repository":{"nameWithOwner":"team/private"},
                    "latestOpinion":{"nodes":[]},"reviewThreads":{"totalCount":0},
                    "recentReviews":{"nodes":[],"pageInfo":{"hasPreviousPage":false}}
                }}}})
            };
            Ok(ApiResponse {
                status: 200,
                headers: BTreeMap::new(),
                body,
            })
        })
    }
}

fn github(threads: Vec<(bool, bool)>) -> Arc<GitHub> {
    Arc::new(GitHub {
        threads,
        queries: Mutex::new(Vec::new()),
    })
}

/// The view on `route` as the first account, its page read to the end.
fn opened(
    cx: &mut gpui_kit::TestAppContext,
    transport: Arc<GitHub>,
    source: Arc<Fixture>,
    route: Route,
) -> (AnyWindowHandle, Entity<GitHubView>) {
    let (handle, view) = cx.update(|cx| {
        if !cx.has_global::<crate::settings::Settings>() {
            setup(cx);
        }
        cx.set_global(Runtime::for_test(cx.background_executor().clone()));
        gpui_kit::open_window(Default::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut view = GitHubView::new(window, cx);
                view.clients = GitHubClients::with_transport(transport);
                view.reviews = source;
                view.active = true;
                view.change_account(Some(account("First")), cx);
                view.navigate(route, cx);
                view
            })
        })
        .unwrap()
    });
    cx.run_until_parked();
    (handle, view)
}

fn events(
    cx: &mut gpui_kit::TestAppContext,
    view: &Entity<GitHubView>,
) -> Rc<RefCell<Vec<String>>> {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let recorded = seen.clone();
    cx.update(|cx| {
        cx.subscribe(view, move |_, event: &GitHubEvent, _| {
            recorded.borrow_mut().push(match event {
                GitHubEvent::PrepareAssistantReReview {
                    client,
                    pull,
                    reviewed_head,
                } => format!(
                    "rereview {} {} {}",
                    client.account.key(),
                    pull.key(),
                    reviewed_head.as_deref().unwrap_or("none")
                ),
                GitHubEvent::OpenSavedResult { id, publish } => format!(
                    "open {id} {}",
                    publish.as_ref().map_or("view".into(), PullRef::key)
                ),
                _ => "other".into(),
            })
        })
        .detach();
    });
    seen
}

#[gpui_kit::test]
fn the_tab_lists_at_most_25_runs_newest_first_with_status_time_and_sha(
    cx: &mut gpui_kit::TestAppContext,
) {
    // Thirty runs, oldest first and shuffled in pairs: the tab shows the 25
    // newest, newest first, as Electron's listByPr with limit 25 does.
    let mut runs: Vec<Value> = (0..30)
        .map(|index| {
            let status = ["completed", "failed", "running", "pending"][index % 4];
            let head = (index % 3 != 0).then_some(HEAD);
            run(
                index,
                1_700_000_000_000.0 + index as f64 * 60_000.0,
                status,
                head,
                Value::Null,
            )
        })
        .collect();
    runs.swap(3, 28);
    let source = Fixture::new(runs);
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        source.clone(),
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    // Every spelling a run can be saved under: the configured organization's
    // ("team"), GitHub's ("Team/Private") and the lowercase, each once.
    let spelled = |owner: &str, repo: &str| (owner.to_string(), repo.to_string(), 7, LIMIT);
    assert_eq!(
        source.reads(),
        vec![
            spelled("team", "Private"),
            spelled("team", "private"),
            spelled("Team", "Private"),
            spelled("Team", "private"),
        ]
    );
    cx.update(|cx| {
        let view = view.read(cx);
        let runs = view
            .data
            .as_ref()
            .unwrap()
            .ai_reviews
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
        let ids: Vec<_> = runs.rows.iter().map(|run| run.id.clone()).collect();
        let expected: Vec<_> = (5..30).rev().map(|index| format!("run-{index}")).collect();
        assert_eq!(ids, expected, "25 newest, newest first");
        let utc = jiff::tz::TimeZone::UTC;
        assert_eq!(
            run_line(&runs.rows[0], &utc),
            "failed · Nov 14, 10:42 PM · abcdef012345"
        );
        // A run without a reviewed head shows no SHA, as Electron's list.
        assert_eq!(run_line(&runs.rows[2], &utc), "pending · Nov 14, 10:40 PM");
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // The rows below the fold are not drawn; the 25 are checked above.
        assert!(window.try_find(("github-ai-review-open", 0usize)).is_some());
        assert!(
            window
                .try_find(("github-ai-review-open", 25usize))
                .is_none()
        );
        // Electron offers publishing only for a completed run: the newest
        // failed, the next completed.
        assert!(
            window
                .try_find(("github-ai-review-publish", 0usize))
                .is_none()
        );
        assert!(
            window
                .try_find(("github-ai-review-publish", 1usize))
                .is_some()
        );
        assert!(window.try_find(("github-ai-review-open", 1usize)).is_some());
        assert!(window.try_find("github-last-ai-review-open").is_none());
    })
    .unwrap();
}

#[gpui_kit::test]
fn open_publish_and_re_review_hand_off_the_right_pr_and_sha(cx: &mut gpui_kit::TestAppContext) {
    let source = Fixture::new(vec![
        run(1, 2_000.0, "completed", Some(OLDER), Value::Null),
        run(0, 1_000.0, "completed", Some(HEAD), Value::Null),
    ]);
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        source,
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    let seen = events(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(("github-ai-review-open", 1usize), cx);
        window.click(("github-ai-review-publish", 0usize), cx);
        window.click("github-ai-reviews-rereview", cx);
    })
    .unwrap();
    // Publishing carries the PR the run was listed under, and Re-review
    // the newest run's reviewed head.
    assert_eq!(
        *seen.borrow(),
        vec![
            "open result-0 view".to_string(),
            format!("open result-1 {}", pull(7).key()),
            format!(
                "rereview {} {} {OLDER}",
                account("First").key(),
                pull(7).key()
            ),
        ]
    );
}

#[gpui_kit::test]
fn a_pr_without_runs_offers_the_first_review_with_electrons_unscoped_prompt(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        Fixture::new(Vec::new()),
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    let seen = events(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(window.try_find(("github-ai-review-open", 0usize)).is_none());
        window.click("github-ai-reviews-first", cx);
    })
    .unwrap();
    // No reviewed head: Electron's unscoped re-review.
    assert_eq!(
        *seen.borrow(),
        vec![format!(
            "rereview {} {} none",
            account("First").key(),
            pull(7).key()
        )]
    );
}

#[gpui_kit::test]
fn an_account_switch_or_pr_change_drops_stale_results(cx: &mut gpui_kit::TestAppContext) {
    let source = Fixture::new(vec![run(0, 1_000.0, "completed", Some(HEAD), Value::Null)]);
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        source,
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    let seen = events(cx, &view);
    let stale_runs = || {
        Some(Ok(Runs::newest(
            vec![summary(run(
                9,
                9_000.0,
                "completed",
                Some(OLDER),
                Value::Null,
            ))],
            0,
            LIMIT,
        )))
    };
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(view.data.as_ref().unwrap().ai_reviews.is_some());
            // Another account: the shown runs go at once, and a read begun
            // for the first account is not accepted.
            let stale = view.selection.begin().unwrap();
            view.change_account(Some(account("Second")), cx);
            assert!(view.data.is_none());
            view.receive_load(
                super::super::LoadContext {
                    ticket: stale,
                    force: false,
                    more: false,
                    write_key: None,
                    can_unlock: true,
                },
                Ok(super::super::PageData {
                    ai_reviews: stale_runs(),
                    ..Default::default()
                }),
            );
            assert!(view.data.is_none(), "another account's read is dropped");
            // Another PR: the same.
            view.navigate(Route::Pull(pull(7), PullTab::AiReviews), cx);
            let stale = view.selection.begin().unwrap();
            view.navigate(Route::Pull(pull(8), PullTab::AiReviews), cx);
            assert!(view.data.is_none());
            view.receive_load(
                super::super::LoadContext {
                    ticket: stale,
                    force: false,
                    more: false,
                    write_key: None,
                    can_unlock: true,
                },
                Ok(super::super::PageData {
                    ai_reviews: stale_runs(),
                    ..Default::default()
                }),
            );
            assert!(view.data.is_none(), "another PR's read is dropped");
            // A hand-off from a page that is no longer shown does nothing.
            view.re_review(&pull(7), Some(OLDER), cx);
        })
    });
    assert!(seen.borrow().is_empty());
}

#[gpui_kit::test]
fn the_banner_says_up_to_date_when_the_head_and_thread_counts_match(
    cx: &mut gpui_kit::TestAppContext,
) {
    // One unresolved thread, one resolved and outdated: the run recorded
    // unresolved 1 and outdated 1.
    let transport = github(vec![(false, false), (true, true)]);
    let stats = json!({"total":2,"unresolved":1,"outdated":1});
    let source = Fixture::new(vec![
        run(1, 2_000.0, "completed", Some(HEAD), stats),
        run(0, 1_000.0, "completed", Some(OLDER), Value::Null),
    ]);
    let (handle, view) = opened(
        cx,
        transport.clone(),
        source.clone(),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    assert!(source.reads().iter().all(|read| read.2 == 7 && read.3 == 1));
    assert!(
        transport
            .queries
            .lock()
            .unwrap()
            .iter()
            .any(|query| query.contains("NativeAiReviewThreads"))
    );
    cx.update(|cx| {
        let view = view.read(cx);
        let Some(Slot::Ready(Some(Ok(banner)))) = &view.last_review else {
            panic!("the banner was not read");
        };
        assert_eq!(banner.latest.id, "run-1");
        assert!(!banner.refresh);
        assert!(!banner.threads_unchecked);
    });
    let seen = events(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("github-last-ai-review-open", cx);
        window.click("github-last-ai-review-rereview", cx);
    })
    .unwrap();
    let seen = seen.borrow();
    assert_eq!(seen[0], "open result-1 view");
    assert!(seen[1].ends_with(HEAD));
}

#[gpui_kit::test]
fn the_banner_says_refresh_needed_when_the_head_or_thread_counts_differ(
    cx: &mut gpui_kit::TestAppContext,
) {
    for (head, stats, threads) in [
        // The reviewed head is not the PR's.
        (OLDER, Value::Null, vec![]),
        // The same head, but a thread was opened since.
        (
            HEAD,
            json!({"total":1,"unresolved":1,"outdated":0}),
            vec![(false, false), (false, false)],
        ),
        // The same head and unresolved count, but a thread became outdated.
        (
            HEAD,
            json!({"total":1,"unresolved":1,"outdated":0}),
            vec![(false, true)],
        ),
    ] {
        let source = Fixture::new(vec![run(0, 1_000.0, "completed", Some(head), stats)]);
        let (_, view) = opened(
            cx,
            github(threads),
            source,
            Route::Pull(pull(7), PullTab::Conversation),
        );
        cx.update(|cx| {
            let banner = view.read(cx).last_review.clone();
            let Some(Slot::Ready(Some(Ok(banner)))) = banner else {
                panic!("the banner was not read");
            };
            assert!(banner.refresh, "refresh needed");
        });
    }
}

#[test]
fn staleness_follows_electrons_head_and_thread_count_rules() {
    let stats = json!({"total":3,"unresolved":2,"outdated":1});
    let now = |unresolved, outdated| {
        Some(ThreadCounts {
            unresolved,
            outdated,
        })
    };
    let reviewed = summary(run(0, 1.0, "completed", Some(HEAD), stats.clone()));
    assert!(!needs_refresh(&reviewed, HEAD, now(2, 1)));
    assert!(needs_refresh(&reviewed, OLDER, now(2, 1)));
    assert!(needs_refresh(&reviewed, HEAD, now(1, 1)));
    assert!(needs_refresh(&reviewed, HEAD, now(2, 0)));
    // Unread threads: only the head decides, and the banner says so.
    assert!(!needs_refresh(&reviewed, HEAD, None));
    assert!(Banner::new(reviewed.clone(), HEAD, None).threads_unchecked);
    // Without recorded counts the threads are never compared.
    let headless = summary(run(0, 1.0, "completed", Some(HEAD), Value::Null));
    assert!(!needs_refresh(&headless, HEAD, now(9, 9)));
    assert!(!Banner::new(headless, HEAD, None).threads_unchecked);
    // Without a reviewed head only the counts decide.
    let unknown = summary(run(0, 1.0, "completed", None, stats));
    assert!(!needs_refresh(&unknown, OLDER, now(2, 1)));
    assert!(needs_refresh(&unknown, OLDER, now(3, 1)));
}

#[gpui_kit::test]
fn an_unreadable_review_list_is_shown_and_never_fails_the_pr_page(
    cx: &mut gpui_kit::TestAppContext,
) {
    for route in [
        Route::Pull(pull(7), PullTab::AiReviews),
        Route::Pull(pull(7), PullTab::Conversation),
    ] {
        let source = Arc::new(Fixture {
            runs: Mutex::new(Vec::new()),
            reads: Mutex::new(Vec::new()),
            fail: true,
            stall: false,
        });
        let (_, view) = opened(cx, github(Vec::new()), source, route);
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.error.is_none());
            let data = view.data.as_ref().unwrap();
            assert!(data.pull.is_some());
            assert!(
                matches!(&data.ai_reviews, Some(Err(_)))
                    || matches!(&view.last_review, Some(Slot::Ready(Some(Err(_)))))
            );
        });
    }
}

#[gpui_kit::test]
fn runs_saved_under_any_spelling_are_found_once(cx: &mut gpui_kit::TestAppContext) {
    // Electron saved the configured organization's and GitHub's spelling;
    // native's lowercase is also read. One run saved under two spellings is
    // listed once, and another PR's run is never listed.
    let source = Fixture::saved(vec![
        (
            "Team",
            "Private",
            7,
            run(2, 3_000.0, "completed", Some(HEAD), Value::Null),
        ),
        (
            "team",
            "Private",
            7,
            run(1, 2_000.0, "failed", Some(OLDER), Value::Null),
        ),
        (
            "team",
            "private",
            7,
            run(1, 2_000.0, "failed", Some(OLDER), Value::Null),
        ),
        (
            "TEAM",
            "PRIVATE",
            7,
            run(5, 9_000.0, "completed", None, Value::Null),
        ),
        (
            "Team",
            "Private",
            8,
            run(6, 9_000.0, "completed", None, Value::Null),
        ),
    ]);
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        source,
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    cx.update(|cx| {
        let view = view.read(cx);
        let Some(Ok(runs)) = &view.data.as_ref().unwrap().ai_reviews else {
            panic!("the runs were not read");
        };
        let ids: Vec<_> = runs.rows.iter().map(|run| run.id.as_str()).collect();
        // `TEAM/PRIVATE` is no spelling GitHub, the configuration or native
        // uses, so Electron could not have saved it either.
        assert_eq!(ids, ["run-2", "run-1"]);
    });
}

#[test]
fn spellings_put_the_configured_and_github_spelling_before_the_lowercase() {
    let transport = github(Vec::new());
    let clients = GitHubClients::with_transport(transport);
    let spelled = |owner: &str, repo: &str| (owner.to_string(), repo.to_string());
    for (organization, expected) in [
        (
            "TeaM",
            vec![
                spelled("TeaM", "Private"),
                spelled("TeaM", "private"),
                spelled("Team", "Private"),
                spelled("Team", "private"),
                spelled("team", "Private"),
                spelled("team", "private"),
            ],
        ),
        // Another organization's spelling never names this PR's owner.
        (
            "other",
            vec![
                spelled("Team", "Private"),
                spelled("Team", "private"),
                spelled("team", "Private"),
                spelled("team", "private"),
            ],
        ),
    ] {
        let client = clients.for_account(AccountScope::new("First", organization).unwrap());
        let found = futures::executor::block_on(spellings(&client, &pull(7), false));
        assert_eq!(found, expected);
    }
}

#[gpui_kit::test]
fn a_stalled_review_service_never_holds_back_the_conversation(cx: &mut gpui_kit::TestAppContext) {
    let source = Arc::new(Fixture {
        runs: Mutex::new(Vec::new()),
        reads: Mutex::new(Vec::new()),
        fail: false,
        stall: true,
    });
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        source.clone(),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(!view.loading, "the page read finished");
        let data = view.data.as_ref().unwrap();
        assert!(data.pull.is_some());
        assert!(
            data.rows
                .iter()
                .any(|row| row.body.as_deref() == Some(COMMENT))
        );
        assert!(
            matches!(view.last_review, Some(Slot::Loading)),
            "the banner is still being read"
        );
    });
    assert!(!source.reads().is_empty(), "the banner read started");
}

/// One change to what the view shows.
type Change = dyn Fn(&mut GitHubView, &mut Context<GitHubView>);

#[gpui_kit::test]
fn a_banner_read_begun_before_any_change_is_never_shown(cx: &mut gpui_kit::TestAppContext) {
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        Fixture::new(Vec::new()),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    let banner = || {
        Some(Ok(Banner::new(
            summary(run(0, 1.0, "completed", Some(OLDER), Value::Null)),
            HEAD,
            None,
        )))
    };
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            // Each change: another account, another PR, another tab, a
            // Refresh of the page, leaving the view.
            let changes: [&Change; 5] = [
                &|view, cx| view.change_account(Some(account("Second")), cx),
                &|view, cx| view.navigate(Route::Pull(pull(8), PullTab::Conversation), cx),
                &|view, cx| view.navigate(Route::Pull(pull(7), PullTab::Files), cx),
                &|view, cx| view.load(true, false, cx),
                &|view, cx| view.set_active(false, cx),
            ];
            for change in changes {
                view.set_active(true, cx);
                view.change_account(Some(account("First")), cx);
                view.navigate(Route::Pull(pull(7), PullTab::Conversation), cx);
                let generation = view.banner_generation;
                change(view, cx);
                view.receive_banner(generation, banner());
                assert!(
                    !matches!(view.last_review, Some(Slot::Ready(Some(_)))),
                    "a stale banner was shown"
                );
            }
            // Unchanged, the same read is shown.
            let generation = view.banner_generation;
            view.receive_banner(generation, banner());
            assert!(matches!(view.last_review, Some(Slot::Ready(Some(Ok(_))))));
        })
    });
}

#[gpui_kit::test]
fn the_ai_reviews_tab_has_no_shared_empty_state(cx: &mut gpui_kit::TestAppContext) {
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        Fixture::new(vec![run(0, 1.0, "completed", Some(HEAD), Value::Null)]),
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(view.data.as_ref().unwrap().rows.is_empty());
            assert!(!view.lists_rows(), "no 'No items' under the runs");
            view.navigate(Route::Pull(pull(7), PullTab::Conversation), cx);
            assert!(view.lists_rows());
        })
    });
}
