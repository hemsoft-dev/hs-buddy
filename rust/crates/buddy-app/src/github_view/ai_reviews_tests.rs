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

/// The PR's runs, as Convex would return them, and every read made.
struct Fixture {
    runs: Mutex<Vec<Value>>,
    reads: Mutex<Vec<(String, u8)>>,
    fail: bool,
}
impl Fixture {
    fn new(runs: Vec<Value>) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::new(runs),
            reads: Mutex::new(Vec::new()),
            fail: false,
        })
    }
}
impl Source for Fixture {
    fn runs<'a>(&'a self, pull: &'a PullRef, limit: u8) -> Reading<'a, Result<Runs, String>> {
        Box::pin(async move {
            self.reads.lock().unwrap().push((pull.key(), limit));
            if self.fail {
                return Err("Convex is unavailable".into());
            }
            let rows = self
                .runs
                .lock()
                .unwrap()
                .iter()
                .cloned()
                .map(summary)
                .collect();
            Ok(Runs::newest(rows, 0, limit))
        })
    }
}

/// GitHub for one PR at [`HEAD`], with `threads` as (resolved, outdated).
struct GitHub {
    threads: Vec<(bool, bool)>,
    queries: Mutex<Vec<String>>,
}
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
            let empty = json!({"nodes":[],"pageInfo":{"hasNextPage":false,"endCursor":null}});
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
            } else if query.contains("NativePullComments") {
                json!({"data":{"repository":{"pullRequest":{"comments":empty}}}})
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
                    instructions,
                } => format!(
                    "rereview {} {} {instructions}",
                    client.account.key(),
                    pull.key()
                ),
                GitHubEvent::OpenSavedResult { id, publish } => format!("open {id} {publish}"),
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
    assert_eq!(*source.reads.lock().unwrap(), vec![(pull(7).key(), LIMIT)]);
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
    let url = pull(7).web_url();
    assert_eq!(
        *seen.borrow(),
        vec![
            "open result-0 false".to_string(),
            "open result-1 true".to_string(),
            format!(
                "rereview {} {} Please re-review {url}. Focus only on changes introduced after commit {OLDER}. Prioritize unresolved or outdated review conversations and verify whether prior findings are addressed.",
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
    assert_eq!(
        *seen.borrow(),
        vec![format!(
            "rereview {} {} Please do a targeted re-review on {}. Focus on newly pushed commits and unresolved review conversations.",
            account("First").key(),
            pull(7).key(),
            pull(7).web_url()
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
    assert_eq!(*source.reads.lock().unwrap(), vec![(pull(7).key(), 1)]);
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
        let banner = view
            .data
            .as_ref()
            .unwrap()
            .last_review
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap();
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
    assert_eq!(seen[0], "open result-1 false");
    assert!(seen[1].ends_with(&re_review_prompt(&pull(7), Some(HEAD))));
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
            let banner = view.read(cx).data.as_ref().unwrap().last_review.clone();
            assert!(banner.unwrap().unwrap().refresh, "refresh needed");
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
        });
        let (_, view) = opened(cx, github(Vec::new()), source, route);
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.error.is_none());
            let data = view.data.as_ref().unwrap();
            assert!(data.pull.is_some());
            assert!(
                matches!(&data.ai_reviews, Some(Err(_)))
                    || matches!(&data.last_review, Some(Err(_)))
            );
        });
    }
}
