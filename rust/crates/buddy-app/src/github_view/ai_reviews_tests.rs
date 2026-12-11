use super::super::tests::{account, setup};
use super::super::{BTreeMap, GitHubClients, PullTab, Route};
use super::*;
use crate::runtime::Runtime;
use buddy_core::copilot_results::summaries::SplitStatus;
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

/// The runs of the shown review state, once read.
fn ready(view: &GitHubView) -> Option<&Reviewed> {
    match view.review_state.as_ref()? {
        Slot::Ready(reviewed) => Some(reviewed),
        _ => None,
    }
}

/// Convex's `listReviewsForPr` over the runs it holds, each under the exact
/// (owner, repo, number) it was saved with: a page reads the number's next
/// `size` runs newest first (any repository), then keeps those whose owner
/// and repository match without regard to case. A page that reads a heavy
/// run beside others is split required, as Convex's per-page read bound
/// does for runs that keep large prompts; a heavy run alone cannot be read
/// at all. Every read made is recorded.
/// A saved run: owner, repo, number, the run, and whether it is too large
/// to read beside others.
type Saved = (String, String, u64, Value, bool);

struct Fixture {
    runs: Mutex<Vec<Saved>>,
    reads: Mutex<Vec<(Option<String>, u8)>>,
    fail: bool,
    /// The read never finishes, as a stalled review service.
    stall: bool,
    /// Runs of this PR the summary parser could not read: counted as skipped
    /// on the first page.
    unreadable: usize,
}
impl Fixture {
    /// Runs saved for `team/private` #7 in native's lowercase.
    fn new(runs: Vec<Value>) -> Arc<Self> {
        Self::saved(
            runs.into_iter()
                .map(|run| ("team", "private", 7, run, false))
                .collect(),
        )
    }
    fn saved(runs: Vec<(&str, &str, u64, Value, bool)>) -> Arc<Self> {
        Arc::new(Self {
            runs: Mutex::new(
                runs.into_iter()
                    .map(|(owner, repo, number, run, heavy)| {
                        (owner.into(), repo.into(), number, run, heavy)
                    })
                    .collect(),
            ),
            reads: Mutex::new(Vec::new()),
            fail: false,
            stall: false,
            unreadable: 0,
        })
    }
    fn reads(&self) -> Vec<(Option<String>, u8)> {
        self.reads.lock().unwrap().clone()
    }
}
impl Source for Fixture {
    fn page<'a>(
        &'a self,
        pull: &'a PullRef,
        cursor: Option<&'a str>,
        size: u8,
    ) -> Reading<'a, Result<RunPage, String>> {
        Box::pin(async move {
            self.reads
                .lock()
                .unwrap()
                .push((cursor.map(str::to_string), size));
            if self.stall {
                futures::future::pending::<()>().await;
            }
            if self.fail {
                return Err("Convex is unavailable".into());
            }
            let mut numbered: Vec<_> = self
                .runs
                .lock()
                .unwrap()
                .iter()
                .filter(|run| run.2 == pull.number)
                .cloned()
                .collect();
            numbered.sort_by(|a, b| {
                b.3["createdAt"]
                    .as_f64()
                    .unwrap()
                    .total_cmp(&a.3["createdAt"].as_f64().unwrap())
            });
            let start: usize = cursor.map_or(0, |cursor| cursor.parse().unwrap());
            let end = (start + usize::from(size)).min(numbered.len());
            let window = &numbered[start..end];
            let next = end.to_string();
            if window.iter().any(|run| run.4) {
                return Ok(RunPage {
                    rows: Vec::new(),
                    skipped: 0,
                    is_done: false,
                    continue_cursor: next,
                    split_cursor: Some(format!("{}", start + window.len() / 2)),
                    split_status: Some(SplitStatus::SplitRequired),
                });
            }
            Ok(RunPage {
                rows: window
                    .iter()
                    .filter(|run| {
                        run.0.eq_ignore_ascii_case(pull.repository.owner())
                            && run.1.eq_ignore_ascii_case(pull.repository.name())
                    })
                    .map(|run| summary(run.3.clone()))
                    .collect(),
                skipped: if start == 0 { self.unreadable } else { 0 },
                is_done: end == numbered.len(),
                continue_cursor: next,
                split_cursor: None,
                split_status: None,
            })
        })
    }
}

/// GitHub for one PR at [`HEAD`], with `threads` as (resolved, outdated)
/// and one comment.
struct GitHub {
    /// The PR's review threads as (resolved, outdated); a test can change them.
    threads: Mutex<Vec<(bool, bool)>>,
    queries: Mutex<Vec<String>>,
    /// The PR's head, which a test can move as a push would.
    head: Mutex<String>,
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
                    .lock()
                    .unwrap()
                    .iter()
                    .map(
                        |(resolved, outdated)| json!({"isResolved":resolved,"isOutdated":outdated}),
                    )
                    .collect();
                json!({"data":{"repository":{"pullRequest":{"reviewThreads":{
                    "nodes":nodes,"pageInfo":{"hasNextPage":false,"endCursor":null}}}}}})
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
                    "headRefOid":*self.head.lock().unwrap(),"changedFiles":1,"isDraft":false,"reviewDecision":null,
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
        threads: Mutex::new(threads),
        queries: Mutex::new(Vec::new()),
        head: Mutex::new(HEAD.into()),
    })
}

/// The view on `route` as the first account, its page read to the end.
fn opened(
    cx: &mut gpui_kit::TestAppContext,
    transport: Arc<GitHub>,
    source: Arc<Fixture>,
    route: Route,
) -> (AnyWindowHandle, Entity<GitHubView>) {
    let (handle, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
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
        }))
        .unwrap();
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
    // One page of 25 is the 25 newest.
    assert_eq!(source.reads(), vec![(None, LIMIT)]);
    cx.update(|cx| {
        let view = view.read(cx);
        let runs = &ready(view).expect("the runs were read").runs;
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
    let stale = || {
        ReviewRead::Found(
            Box::new(Reviewed {
                runs: Runs::newest(
                    vec![summary(run(
                        9,
                        9_000.0,
                        "completed",
                        Some(OLDER),
                        Value::Null,
                    ))],
                    0,
                    LIMIT,
                ),
                banner: None,
            }),
            None,
        )
    };
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(ready(view).is_some());
            // Another account: the shown runs go at once, and a read begun
            // for the first account is not accepted.
            let generation = view.review_generation;
            view.change_account(Some(account("Second")), cx);
            assert!(view.review_state.is_none());
            view.receive_reviews(generation, "key", stale());
            assert!(
                view.review_state.is_none(),
                "another account's read is dropped"
            );
            // Another PR: the same.
            view.change_account(Some(account("First")), cx);
            view.navigate(Route::Pull(pull(7), PullTab::AiReviews), cx);
            let generation = view.review_generation;
            view.navigate(Route::Pull(pull(8), PullTab::AiReviews), cx);
            view.receive_reviews(generation, "key", stale());
            assert!(view.review_state.is_none(), "another PR's read is dropped");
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
    assert_eq!(
        source.reads(),
        vec![(None, LIMIT)],
        "B2: the banner reads with the tab's page size"
    );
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
        let Some(banner) = ready(view).and_then(|reviewed| reviewed.banner.as_ref()) else {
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
            let Some(banner) = ready(view.read(cx)).and_then(|r| r.banner.clone()) else {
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
    assert!(
        Banner::new(std::slice::from_ref(&reviewed), HEAD, None)
            .unwrap()
            .threads_unchecked
    );
    // Without recorded counts the threads are never compared.
    let headless = summary(run(0, 1.0, "completed", Some(HEAD), Value::Null));
    assert!(!needs_refresh(&headless, HEAD, now(9, 9)));
    assert!(
        !Banner::new(&[headless], HEAD, None)
            .unwrap()
            .threads_unchecked
    );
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
            unreadable: 0,
        });
        let (_, view) = opened(cx, github(Vec::new()), source, route);
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.error.is_none());
            let data = view.data.as_ref().unwrap();
            assert!(data.pull.is_some());
            assert!(matches!(&view.review_state, Some(Slot::Failed(_))));
        });
    }
}

/// S1: every run whose owner and repository equal the PR's without regard to
/// case is found, within the 25 newest, however its owner was spelled when
/// saved; another repository's or PR's runs never are.
#[gpui_kit::test]
fn runs_saved_under_any_owner_casing_are_found(cx: &mut gpui_kit::TestAppContext) {
    let saved = |owner, repo, number, index, created| {
        (
            owner,
            repo,
            number,
            run(index, created, "completed", Some(HEAD), Value::Null),
            false,
        )
    };
    let mut runs = vec![
        saved("TEAM", "Private", 7, 1, 1_000.0),
        saved("Team", "PRIVATE", 7, 2, 2_000.0),
        saved("team", "private", 7, 3, 3_000.0),
        saved("team", "public", 7, 4, 4_000.0),
        saved("other", "private", 7, 5, 5_000.0),
        saved("Team", "Private", 8, 6, 6_000.0),
    ];
    // Thirty newer runs of other repositories' PR 7 come first: the reader
    // follows the pages past them.
    for index in 0..30 {
        runs.push(saved(
            "elsewhere",
            "repo",
            7,
            100 + index,
            10_000.0 + index as f64,
        ));
    }
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        Fixture::saved(runs),
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    cx.update(|cx| {
        let view = view.read(cx);
        let runs = &ready(view).expect("the runs were read").runs;
        let ids: Vec<_> = runs.rows.iter().map(|run| run.id.as_str()).collect();
        assert_eq!(ids, ["run-3", "run-2", "run-1"]);
        assert!(!runs.truncated);
    });
}

/// L1: pages split required by large runs are read again smaller, a run too
/// large to read alone is skipped and counted, and the 25 newest readable
/// runs are still shown newest first.
#[test]
fn a_split_required_page_is_read_smaller_and_an_unreadable_run_is_skipped() {
    let saved = |index: usize, heavy| {
        let created = 100_000.0 - index as f64;
        (
            "team",
            "private",
            7,
            run(index, created, "completed", Some(HEAD), Value::Null),
            heavy,
        )
    };
    // Thirty runs, newest first; the 3rd and the 20th are too large to read.
    let source = Fixture::saved(
        (0..30)
            .map(|index| saved(index, index == 2 || index == 19))
            .collect(),
    );
    let runs = futures::executor::block_on(read_runs(source.as_ref(), &pull(7), LIMIT)).unwrap();
    let ids: Vec<_> = runs.rows.iter().map(|run| run.id.clone()).collect();
    let expected: Vec<_> = (0..30)
        .filter(|index| *index != 2 && *index != 19)
        .take(25)
        .map(|index| format!("run-{index}"))
        .collect();
    assert_eq!(ids, expected);
    assert_eq!(runs.skipped, 2, "each unreadable run is counted");
    assert!(!runs.truncated);
    // The first request asked for 25 and was split required, so it was asked
    // for again smaller.
    let reads = source.reads();
    assert_eq!(reads[0], (None, LIMIT));
    assert!(reads[1].1 < LIMIT && reads[1].0.is_none());
    assert!(reads.len() <= MAX_REQUESTS);
}

/// L1: a reader facing only unreadable runs still completes, shows nothing
/// and counts them; one that always gets split pages stops at its bound.
#[test]
fn the_reader_always_completes() {
    let heavy: Vec<_> = (0..3)
        .map(|index| {
            (
                "team",
                "private",
                7,
                run(index, 10.0 - index as f64, "completed", None, Value::Null),
                true,
            )
        })
        .collect();
    let source = Fixture::saved(heavy);
    let runs = futures::executor::block_on(read_runs(source.as_ref(), &pull(7), LIMIT)).unwrap();
    assert!(runs.rows.is_empty());
    assert_eq!(runs.skipped, 3);
    /// Convex answering split required without ever moving on.
    struct Stuck;
    impl Source for Stuck {
        fn page<'a>(
            &'a self,
            _: &'a PullRef,
            cursor: Option<&'a str>,
            _: u8,
        ) -> Reading<'a, Result<RunPage, String>> {
            let next = cursor.map_or_else(
                || "0".to_string(),
                |cursor| (cursor.parse::<u64>().unwrap() + 1).to_string(),
            );
            Box::pin(async move {
                Ok(RunPage {
                    rows: Vec::new(),
                    skipped: 0,
                    is_done: false,
                    continue_cursor: next,
                    split_cursor: Some("split".into()),
                    split_status: Some(SplitStatus::SplitRequired),
                })
            })
        }
    }
    let runs = futures::executor::block_on(read_runs(&Stuck, &pull(7), LIMIT)).unwrap();
    assert!(runs.truncated, "stopped at its request bound");
}

#[gpui_kit::test]
fn a_stalled_review_service_never_holds_back_the_conversation(cx: &mut gpui_kit::TestAppContext) {
    let source = Arc::new(Fixture {
        runs: Mutex::new(Vec::new()),
        reads: Mutex::new(Vec::new()),
        fail: false,
        stall: true,
        unreadable: 0,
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
            matches!(view.review_state, Some(Slot::Loading)),
            "the banner is still being read"
        );
    });
    assert!(!source.reads().is_empty(), "the banner read started");
}

/// B1: a Conversation shown again with retained data gets its banner back.
#[gpui_kit::test]
fn returning_to_a_retained_conversation_reads_its_banner_again(cx: &mut gpui_kit::TestAppContext) {
    let source = Fixture::new(vec![run(0, 1.0, "completed", Some(OLDER), Value::Null)]);
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        source.clone(),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    for round in 0..2 {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                assert!(
                    ready(view).is_some_and(|reviewed| reviewed.banner.is_some()),
                    "round {round}: B1 the banner is shown"
                );
                view.skip_preference_sync = true;
                // Open review, or another section: the view is left.
                view.set_active(false, cx);
                assert!(view.review_state.is_none());
                assert!(view.data.is_some(), "the page is retained");
                view.set_active(true, cx);
                assert!(
                    view.review_state.is_some(),
                    "round {round}: B1 a banner read is scheduled on return"
                );
            })
        });
        cx.run_until_parked();
    }
    assert_eq!(source.reads().len(), 3, "the first read and one per return");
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
        let runs = vec![summary(run(0, 1.0, "completed", Some(OLDER), Value::Null))];
        ReviewRead::Found(
            Box::new(Reviewed {
                banner: Banner::new(&runs, HEAD, None),
                runs: Runs::newest(runs, 0, LIMIT),
            }),
            None,
        )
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
                let generation = view.review_generation;
                change(view, cx);
                view.receive_reviews(generation, "key", banner());
                assert!(ready(view).is_none(), "a stale banner was shown");
            }
            // Unchanged, the same read is shown.
            let generation = view.review_generation;
            view.receive_reviews(generation, "key", banner());
            assert!(ready(view).is_some_and(|r| r.banner.is_some()));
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

/// The newest saved runs of `team/private` #7 after `others` newer runs of PR
/// 7 in another repository: `runs` as (index, status, reviewed head), newest
/// first.
fn behind_others(others: usize, runs: &[(usize, &str, &str)]) -> Arc<Fixture> {
    let mut saved: Vec<(&str, &str, u64, Value, bool)> = (0..others)
        .map(|index| {
            let created = 1_000_000.0 - index as f64;
            (
                "elsewhere",
                "repo",
                7,
                run(
                    10_000 + index,
                    created,
                    "completed",
                    Some(HEAD),
                    Value::Null,
                ),
                false,
            )
        })
        .collect();
    for (position, (index, status, head)) in runs.iter().enumerate() {
        let created = 1_000.0 - position as f64;
        saved.push((
            "team",
            "private",
            7,
            run(*index, created, status, Some(head), Value::Null),
            false,
        ));
    }
    Fixture::saved(saved)
}

fn shown_banner(cx: &mut gpui_kit::TestAppContext, view: &Entity<GitHubView>) -> Option<Banner> {
    cx.update(|cx| ready(view.read(cx)).and_then(|reviewed| reviewed.banner.clone()))
}

/// B2: 70 newer runs of PR 7 in another repository never hide this PR's
/// banner: it reads with the tab's page size.
#[gpui_kit::test]
fn other_repositories_runs_never_hide_the_banner(cx: &mut gpui_kit::TestAppContext) {
    let source = behind_others(70, &[(1, "completed", OLDER)]);
    let (_, view) = opened(
        cx,
        github(Vec::new()),
        source.clone(),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    let banner = shown_banner(cx, &view).expect("B2: the banner is shown");
    assert_eq!(banner.latest.id, "run-1");
    assert!(banner.refresh);
    assert!(source.reads().iter().all(|read| read.1 == LIMIT));
}

/// B2: a read that stops at its request bound before finding this PR's run
/// says it could not confirm the review and offers Retry; Retry, and a
/// Refresh, continue past where it stopped instead of repeating the miss.
#[gpui_kit::test]
fn a_truncated_banner_read_offers_retry_and_continues_past_its_stop(
    cx: &mut gpui_kit::TestAppContext,
) {
    // More other-repository runs than one read's request bound covers twice.
    let others = usize::from(LIMIT) * MAX_REQUESTS * 2 + 10;
    let source = behind_others(others, &[(1, "completed", HEAD)]);
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        source,
        Route::Pull(pull(7), PullTab::Conversation),
    );
    assert!(cx.update(|cx| matches!(view.read(cx).review_state, Some(Slot::Unconfirmed))));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("github-last-ai-review-retry", cx);
    })
    .unwrap();
    cx.run_until_parked();
    // The newest pages and one more read's worth: still short, still says so.
    assert!(cx.update(|cx| matches!(view.read(cx).review_state, Some(Slot::Unconfirmed))));
    // A Refresh continues further still and finds the run.
    cx.update(|cx| view.update(cx, |view, cx| view.load(true, false, cx)));
    cx.run_until_parked();
    let banner = shown_banner(cx, &view).expect("B2: the run is found");
    assert_eq!(banner.latest.id, "run-1");
    assert!(!banner.refresh);
}

/// R7: a failed newest run on an unchanged head neither makes the PR "Up to
/// date" nor scopes the re-review; the newest completed run does.
#[gpui_kit::test]
fn an_unfinished_or_failed_run_never_counts_as_reviewed(cx: &mut gpui_kit::TestAppContext) {
    // The newest run failed at the PR's head; the one before completed at an
    // older head.
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        behind_others(0, &[(2, "failed", HEAD), (1, "completed", OLDER)]),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    let banner = shown_banner(cx, &view).unwrap();
    assert_eq!(banner.latest.id, "run-2", "the newest run is shown");
    assert_eq!(banner.reviewed.as_ref().unwrap().id, "run-1");
    assert!(banner.refresh, "R7: a failed attempt is not a review");
    let seen = events(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("github-last-ai-review-rereview", cx);
    })
    .unwrap();
    assert!(
        seen.borrow()[0].ends_with(OLDER),
        "R7: scoped from the completed run"
    );
    // Only unfinished or failed runs: Refresh needed, and an unscoped re-review.
    for status in ["failed", "pending", "running"] {
        let (handle, view) = opened(
            cx,
            github(Vec::new()),
            behind_others(0, &[(3, status, HEAD)]),
            Route::Pull(pull(7), PullTab::Conversation),
        );
        let banner = shown_banner(cx, &view).unwrap();
        assert!(banner.reviewed.is_none() && banner.refresh, "R7: {status}");
        let seen = events(cx, &view);
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            window.click("github-last-ai-review-rereview", cx);
        })
        .unwrap();
        assert!(seen.borrow()[0].ends_with("none"), "R7: {status} unscoped");
    }
    // The tab's Re-review follows the same rule.
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        behind_others(0, &[(2, "failed", HEAD), (1, "completed", OLDER)]),
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    let seen = events(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("github-ai-reviews-rereview", cx);
    })
    .unwrap();
    assert!(seen.borrow()[0].ends_with(OLDER), "R7: the tab's base");
}

/// H1: the head the banner compares with is read with the banner, so a
/// Conversation retained while the PR moved never says Up to date.
#[gpui_kit::test]
fn a_banner_shown_again_compares_with_the_current_head(cx: &mut gpui_kit::TestAppContext) {
    // A completed run for the PR's head, without thread counts.
    let transport = github(Vec::new());
    let (_, view) = opened(
        cx,
        transport.clone(),
        behind_others(0, &[(1, "completed", HEAD)]),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    assert!(
        !shown_banner(cx, &view).unwrap().refresh,
        "up to date at first"
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.skip_preference_sync = true;
            view.set_active(false, cx);
        })
    });
    // Commits are pushed while the view is left.
    *transport.head.lock().unwrap() = OLDER.into();
    cx.update(|cx| view.update(cx, |view, cx| view.set_active(true, cx)));
    cx.run_until_parked();
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(
            view.data.as_ref().unwrap().pull.as_ref().unwrap().head_sha,
            HEAD,
            "the page was retained"
        );
    });
    assert!(
        shown_banner(cx, &view).unwrap().refresh,
        "H1: the moved head needs a refresh"
    );
}

/// B2 and R1 on the AI Reviews tab: a read stopped at its request bound
/// says it could not confirm the history with Retry, never "no runs" or
/// Start first review; Retry and Refresh continue past the stop; once found,
/// the Conversation banner, reading the same state, finds the run too.
#[gpui_kit::test]
fn the_tab_never_says_no_history_when_its_read_stops_early(cx: &mut gpui_kit::TestAppContext) {
    let others = usize::from(LIMIT) * MAX_REQUESTS * 2 + 10;
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        behind_others(others, &[(1, "completed", HEAD)]),
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    let unconfirmed = |cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| matches!(view.read(cx).review_state, Some(Slot::Unconfirmed)))
    };
    assert!(unconfirmed(cx), "B2: the stop is said");
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("github-ai-reviews-first").is_none(),
            "no Start first review"
        );
        assert!(window.try_find("github-ai-reviews-rereview").is_none());
        window.click("github-ai-reviews-retry", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert!(unconfirmed(cx), "Retry went further but not far enough");
    cx.update(|cx| view.update(cx, |view, cx| view.load(true, false, cx)));
    cx.run_until_parked();
    cx.update(|cx| {
        let runs = &ready(view.read(cx))
            .expect("B2: Refresh found the run")
            .runs;
        assert_eq!(runs.rows[0].id, "run-1");
    });
    // R1: the banner reads the same state and agrees.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(Route::Pull(pull(7), PullTab::Conversation), cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(shown_banner(cx, &view).expect("R1").latest.id, "run-1");
}

/// B2: a read that finds a run of this PR but stops at its request bound
/// still saves where it stopped; Refresh continues from there and shows the
/// merge, so an older completed run past the stop becomes the base.
#[gpui_kit::test]
fn refresh_advances_a_partly_found_history(cx: &mut gpui_kit::TestAppContext) {
    // The newest run of this PR failed at the PR's head; more than one
    // read's worth of other repositories' runs follow; then the completed
    // run at the same head.
    let others = usize::from(LIMIT) * MAX_REQUESTS + 50;
    let mut saved = vec![(
        "team",
        "private",
        7,
        run(2, 10_000_000.0, "failed", Some(HEAD), Value::Null),
        false,
    )];
    for index in 0..others {
        saved.push((
            "elsewhere",
            "repo",
            7,
            run(
                10_000 + index,
                1_000_000.0 - index as f64,
                "completed",
                Some(HEAD),
                Value::Null,
            ),
            false,
        ));
    }
    saved.push((
        "team",
        "private",
        7,
        run(1, 1.0, "completed", Some(HEAD), Value::Null),
        false,
    ));
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        Fixture::saved(saved),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    let banner = shown_banner(cx, &view).unwrap();
    assert!(
        banner.reviewed.is_none() && banner.refresh,
        "only the failed run so far"
    );
    cx.update(|cx| {
        let runs = &ready(view.read(cx)).unwrap().runs;
        assert!(runs.truncated, "the stop is said");
    });
    cx.update(|cx| view.update(cx, |view, cx| view.load(true, false, cx)));
    cx.run_until_parked();
    let banner = shown_banner(cx, &view).unwrap();
    assert_eq!(
        banner.latest.id, "run-2",
        "the merge keeps the newest run first"
    );
    assert_eq!(
        banner.reviewed.as_ref().map(|run| run.id.as_str()),
        Some("run-1")
    );
    assert!(
        !banner.refresh,
        "B2: the completed run at the head is now the base"
    );
    cx.update(|cx| {
        let runs = &ready(view.read(cx)).unwrap().runs;
        assert_eq!(runs.rows.len(), 2);
        assert!(!runs.truncated, "the history was read to its end");
    });
    let seen = events(cx, &view);
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        window.click("github-last-ai-review-rereview", cx);
    })
    .unwrap();
    assert!(
        seen.borrow()[0].ends_with(HEAD),
        "R7: the merged completed run is the base"
    );
}

/// The banner's thread states are read fresh, like its head: threads
/// resolved since, with the head unchanged, are seen on return at once.
#[gpui_kit::test]
fn the_banner_never_uses_cached_thread_counts(cx: &mut gpui_kit::TestAppContext) {
    let transport = github(vec![(false, false)]);
    let stats = json!({"total":1,"unresolved":1,"outdated":0});
    let (_, view) = opened(
        cx,
        transport.clone(),
        Fixture::new(vec![run(1, 1.0, "completed", Some(HEAD), stats)]),
        Route::Pull(pull(7), PullTab::Conversation),
    );
    assert!(
        !shown_banner(cx, &view).unwrap().refresh,
        "up to date at first"
    );
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.skip_preference_sync = true;
            view.set_active(false, cx);
        })
    });
    // The thread is resolved on GitHub; the head does not move. The return
    // is within the response cache's lifetime.
    *transport.threads.lock().unwrap() = vec![(true, false)];
    cx.update(|cx| view.update(cx, |view, cx| view.set_active(true, cx)));
    cx.run_until_parked();
    assert!(
        shown_banner(cx, &view).unwrap().refresh,
        "the changed count is seen"
    );
}

/// A history whose every run is unreadable is not "no history": the tab
/// counts them and never says none were recorded or offers a first review.
#[gpui_kit::test]
fn unreadable_runs_are_never_shown_as_no_history(cx: &mut gpui_kit::TestAppContext) {
    let source = Arc::new(Fixture {
        runs: Mutex::new(Vec::new()),
        reads: Mutex::new(Vec::new()),
        fail: false,
        stall: false,
        unreadable: 1,
    });
    let (handle, view) = opened(
        cx,
        github(Vec::new()),
        source,
        Route::Pull(pull(7), PullTab::AiReviews),
    );
    cx.update(|cx| {
        let runs = &ready(view.read(cx)).unwrap().runs;
        assert!(runs.rows.is_empty());
        assert_eq!(runs.skipped, 1);
        assert!(!runs.recorded_none());
    });
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        assert!(
            window.try_find("github-ai-reviews-first").is_none(),
            "no Start first review"
        );
    })
    .unwrap();
}
