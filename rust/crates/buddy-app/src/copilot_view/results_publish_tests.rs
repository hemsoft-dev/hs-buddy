use super::*;
use buddy_core::github::{AccountScope, ApiRequest, ApiResponse, GitHubError, Transport};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::{future::Future, pin::Pin};

#[gpui_kit::test]
fn publication_panes_stay_below_filters_at_compact_and_large_sizes(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{Bounds, Point, WindowBounds, WindowOptions, px, size};

    for (width, height) in [(900., 650.), (1200., 820.)] {
        let (handle, view) = cx.foreground_executor().clone().block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            let mut config = buddy_core::config::AppConfig::default();
            config.github.accounts = vec![serde_json::from_value(json!({
                "username":"fixture-user", "org":"fixture-org"
            })).unwrap()];
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            // No Runtime: layout and preparing confirmation cannot access a service.
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(), size: size(px(width), px(height)),
                    })),
                    ..Default::default()
                },
                cx,
                |window, cx| cx.new(|cx| {
                    let mut view = ResultsView::new(window, cx);
                    view.initialized = true;
                    view.selected_id = Some("saved-review".into());
                    view.selected = Some(serde_json::from_value(json!({
                        "_id":"saved-review",
                        "prompt":"Review this pull request for correctness, regressions, security, and missing validation. Return actionable findings as Markdown, with file and line references and a concise summary. You have no tools",
                        "result":"## Synthetic assistant\n\nSaved review paragraph.\n\n".repeat(30),
                        "category":"pr-review", "status":"completed", "model":"fixture-model", "createdAt":1,
                        "metadata":{"owner":"fixture-org", "repo":"native-demo", "prNumber":7,
                            "ghAccount":"fixture-user", "reviewedHeadSha":"a".repeat(40)}
                    })).unwrap());
                    view.rows = vec![serde_json::from_value(json!({
                        "_id":"saved-review", "promptPreview":"Synthetic saved review", "status":"completed",
                        "modelLabel":"fixture-model", "categoryLabel":"pr-review", "createdAt":1, "hasOutput":true
                    })).unwrap()];
                    view.prepare_publication(cx);
                    view
                }),
            )
        })).unwrap();
        cx.update_window(handle, |_, window, cx| {
            for status in [None, Some("Review comment published. This session will not publish this result again."),
                Some("Publication unconfirmed. Check the PR on GitHub before any further action. This session will not resend it.")] {
                if let Some(status) = status {
                    view.update(cx, |view, cx| {
                        view.publication.pending = None;
                        view.publication.attempts.insert("saved-review".into(), status);
                        cx.notify();
                    });
                }
                window.render_frame(cx);
                let paging = window.find("copilot-results-newest").bounds();
                let detail = window.find("copilot-refresh-result").bounds();
                let list = window.find(("copilot-saved-row", 0usize)).bounds();
                assert!(detail.origin.y >= paging.bottom(),
                    "Saved detail overlaps pagination at {width}x{height}: {detail:?}, paging {paging:?}");
                assert_eq!(detail.origin.y, list.origin.y);
                assert!(detail.bottom() <= window.viewport_size().height);
            }
            assert!(!view.read(cx).write_loading);
            assert!(!cx.has_global::<Runtime>());
        }).unwrap();
    }
}

struct Fixture {
    calls: Mutex<Vec<(String, ApiRequest)>>,
    uncertain: bool,
}
impl Transport for Fixture {
    fn request<'a>(
        &'a self,
        account: &'a AccountScope,
        request: ApiRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push((account.key(), request));
            if self.uncertain {
                Err(GitHubError::UnknownWriteResult)
            } else {
                Ok(ApiResponse {
                    status: 201,
                    headers: Default::default(),
                    body: json!({"id":301}),
                })
            }
        })
    }
}
fn setup(
    cx: &mut gpui_kit::TestAppContext,
    uncertain: bool,
) -> (Entity<ResultsView>, Arc<Fixture>) {
    let fixture = Arc::new(Fixture {
        calls: Mutex::default(),
        uncertain,
    });
    let clients = GitHubClients::with_transport(fixture.clone());
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            let mut config = buddy_core::config::AppConfig::default();
            config.github.accounts = vec![
                serde_json::from_value(json!({"username":"fixture-user","org":"fixture-org"}))
                    .unwrap(),
            ];
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| ResultsView::new(window, cx))
            })
        }))
        .unwrap();
    cx.update(|cx| {
        view.update(cx, |view, _| {
            view.publication.clients = clients;
            view.selected_id = Some("saved-review".into());
            view.selected = Some(serde_json::from_value(json!({"_id":"saved-review","prompt":"private prompt", "result":"Saved answer", "category":"pr-review", "status":"completed", "model":"fixture-model", "createdAt":1, "metadata":{"owner":"fixture-org","repo":"native-demo","prNumber":7,"ghAccount":"fixture-user","reviewedHeadSha":"a".repeat(40)}})).unwrap());
        });
    });
    (view, fixture)
}
#[gpui_kit::test]
fn one_confirmed_comment_retains_exact_scope_body_and_never_replays(
    cx: &mut gpui_kit::TestAppContext,
) {
    for uncertain in [false, true] {
        let (view, fixture) = setup(cx, uncertain);
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.prepare_publication(cx);
                assert!(
                    fixture.calls.lock().unwrap().is_empty(),
                    "Preparing must not send"
                );
                view.publication.pending = None; // The production Cancel action.
                view.confirm_publication(cx);
                assert!(
                    fixture.calls.lock().unwrap().is_empty(),
                    "Cancelled confirmation must not send"
                );
                view.prepare_publication(cx);
                view.confirm_publication(cx);
                view.confirm_publication(cx); // Duplicate click before worker completion.
            })
        });
        cx.run_until_parked();
        cx.update(|cx| view.update(cx, |view,cx| {
            assert!(!view.busy());
            let status = view.publication.attempts.get("saved-review").unwrap();
            assert!(status.contains(if uncertain { "unconfirmed" } else { "published" }));
            view.selected = None; // Navigation away, followed by restoring the saved result.
            view.selected = Some(serde_json::from_value(json!({"_id":"saved-review","prompt":"private prompt","result":"Saved answer","category":"pr-review","status":"completed","createdAt":1,"metadata":{"org":"fixture-org","repo":"native-demo","prNumber":7}})).unwrap());
            view.prepare_publication(cx);
            assert!(view.publication.pending.is_none());
            view.confirm_publication(cx);
        }));
        cx.run_until_parked();
        let calls = fixture.calls.lock().unwrap();
        assert_eq!(
            calls.len(),
            1,
            "Neither uncertain nor confirmed attempts may be replayed"
        );
        assert_eq!(calls[0].0, "fixture-org/fixture-user");
        assert_eq!(calls[0].1.method, reqwest::Method::POST);
        assert_eq!(
            calls[0].1.path,
            "/repos/fixture-org/native-demo/issues/7/comments"
        );
        assert_eq!(
            calls[0].1.body.as_ref().unwrap()["body"],
            "## 🤖 AI Review\n\nSaved answer\n\n---\n*Published from HS Buddy — fixture-model review*"
        );
    }
}
#[gpui_kit::test]
fn changed_answer_selection_and_account_configuration_disarm_confirmation(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (view, fixture) = setup(cx, false);
    for change in 0..3 {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.prepare_publication(cx);
                assert!(view.publication.pending.is_some());
                match change {
                    0 => {
                        view.selected.as_mut().unwrap().result = Some("Changed saved answer".into())
                    }
                    1 => view.selected.as_mut().unwrap().id = "another-record".into(),
                    _ => cx.global_mut::<Settings>().config.github.accounts.clear(),
                }
                view.confirm_publication(cx);
                assert!(view.publication.pending.is_none());
            })
        });
        cx.run_until_parked();
        assert!(fixture.calls.lock().unwrap().is_empty());
    }
}
#[gpui_kit::test]
fn settings_change_back_still_discards_the_old_confirmation(cx: &mut gpui_kit::TestAppContext) {
    let (view, fixture) = setup(cx, false);
    cx.update(|cx| view.update(cx, |view, cx| view.prepare_publication(cx)));
    cx.update(|cx| {
        cx.global_mut::<Settings>().config.github.accounts[0].username = "changed".into();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        cx.global_mut::<Settings>().config.github.accounts[0].username = "fixture-user".into();
    });
    cx.run_until_parked();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(view.publication.pending.is_none());
            view.confirm_publication(cx);
        })
    });
    cx.run_until_parked();
    assert!(fixture.calls.lock().unwrap().is_empty());
}

fn review_pull(number: u64) -> buddy_core::github::PullRef {
    buddy_core::github::PullRef::new(
        buddy_core::github::RepositoryRef::parse("fixture-org/native-demo").unwrap(),
        number,
    )
    .unwrap()
}

/// A completed saved review whose metadata names `fixture-org/native-demo`
/// #`number`.
fn saved_review(id: &str, number: u64) -> SavedResult {
    serde_json::from_value(json!({
        "_id": id, "prompt":"Synthetic prompt", "result":"Synthetic answer",
        "category":"pr-review", "status":"completed", "model":"fixture-model", "createdAt":1,
        "metadata":{"owner":"Fixture-Org", "repo":"native-demo", "prNumber":number,
            "ghAccount":"fixture-user", "reviewedHeadSha":"a".repeat(40)}
    }))
    .unwrap()
}

/// A results view with one configured account whose detail reads are
/// recorded, not sent: nothing is read or written, and each response is
/// delivered by the test.
fn with_results(
    cx: &mut gpui_kit::TestAppContext,
    check: impl FnOnce(&mut ResultsView, &mut Context<ResultsView>) + 'static,
) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            let mut config = buddy_core::config::AppConfig::default();
            config.github.accounts = vec![
                serde_json::from_value(json!({"username":"fixture-user", "org":"fixture-org"}))
                    .unwrap(),
            ];
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = ResultsView::new(window, cx);
                    view.initialized = true;
                    view.offline_reads = Some(Vec::new());
                    check(&mut view, cx);
                    view
                })
            })
        }))
        .unwrap();
}

/// The newest detail read started: its ticket and result.
fn last_read(view: &ResultsView) -> (uuid::Uuid, String) {
    view.offline_reads
        .as_ref()
        .unwrap()
        .last()
        .cloned()
        .unwrap()
}

/// Deliver the response of the read with `ticket`, for a result of PR 7.
fn respond(view: &mut ResultsView, read: (uuid::Uuid, String), cx: &mut Context<ResultsView>) {
    let (ticket, id) = read;
    let saved = saved_review(&id, 7);
    view.detail_read(ticket, id, Ok(Some(saved)), cx);
}

/// A PR page's "Publish to PR…" for an AI review run opens its saved result
/// with the publication confirmation prepared, and only for that result.
#[gpui_kit::test]
fn a_pr_pages_publish_opens_the_result_with_its_confirmation_prepared(
    cx: &mut gpui_kit::TestAppContext,
) {
    with_results(cx, |view, cx| {
        view.inspect_with("result-1".into(), Some(review_pull(7)), cx);
        respond(view, last_read(view), cx);
        let pending = view.publication.pending.as_ref().unwrap();
        assert_eq!(pending.result_id, "result-1");
        assert_eq!(pending.pull, review_pull(7));
        // A plain open never prepares publication.
        view.inspect_with("result-1".into(), None, cx);
        respond(view, last_read(view), cx);
        assert!(view.publication.pending.is_none());
        assert!(!view.write_loading);
    });
}

/// The run was listed under one PR but its result names another: nothing is
/// prepared, and the notice names neither the account nor either PR.
#[gpui_kit::test]
fn a_result_for_another_pr_than_its_run_prepares_no_publication(cx: &mut gpui_kit::TestAppContext) {
    with_results(cx, |view, cx| {
        for (listed, saved) in [(7, 9), (9, 7)] {
            view.notice = None;
            view.inspect_with("result-1".into(), Some(review_pull(listed)), cx);
            let (ticket, id) = last_read(view);
            view.detail_read(ticket, id, Ok(Some(saved_review("result-1", saved))), cx);
            assert!(view.publication.pending.is_none());
            let notice = view.notice.clone().unwrap();
            assert!(notice.contains("different pull request"));
            for private in ["fixture-user", "fixture-org", "native-demo", "#7", "#9"] {
                assert!(!notice.contains(private));
            }
        }
    });
}

/// Result A is still loading when "Publish to PR…" is clicked for B: A's
/// response leaves B's intent alone, and B's own response prepares B.
#[gpui_kit::test]
fn an_earlier_results_response_never_consumes_another_results_publish_intent(
    cx: &mut gpui_kit::TestAppContext,
) {
    with_results(cx, |view, cx| {
        view.inspect_with("result-a".into(), None, cx);
        let a = last_read(view);
        view.inspect_with("result-b".into(), Some(review_pull(7)), cx);
        assert_eq!(view.pending_open(), Some("result-b"), "B waits for A");
        respond(view, a, cx);
        assert!(view.publication.pending.is_none(), "A is not published");
        let b = last_read(view);
        assert_eq!(b.1, "result-b", "B's read started after A's response");
        respond(view, b, cx);
        assert_eq!(
            view.publication.pending.as_ref().unwrap().result_id,
            "result-b"
        );
    });
}

/// Round 2: A opened from the PR page is still loading when "Publish to PR…"
/// is clicked for A: the earlier read's response does not consume the
/// intent; the open it queued does, with the confirmation prepared.
#[gpui_kit::test]
fn an_earlier_read_of_the_same_result_never_consumes_its_publish_intent(
    cx: &mut gpui_kit::TestAppContext,
) {
    with_results(cx, |view, cx| {
        view.inspect_with("result-a".into(), None, cx);
        let first = last_read(view);
        view.inspect_with("result-a".into(), Some(review_pull(7)), cx);
        respond(view, first.clone(), cx);
        assert!(view.publication.pending.is_none(), "not the intent's read");
        let second = last_read(view);
        assert_ne!(second.0, first.0, "the queued open is its own request");
        respond(view, second, cx);
        assert_eq!(
            view.publication.pending.as_ref().unwrap().result_id,
            "result-a"
        );
    });
}

/// xorshift64*: deterministic per seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// P1 through seeded interleavings of a PR page's hand-offs (Open review
/// result and Publish to PR… for A or B, each opening the Saved results
/// pane), direct opens in the Saved results list, leaving for GitHub, and
/// responses to any read started (stale ones included). After every step a
/// confirmation exists only for the last publish click's result, and only
/// once its own response arrived; once every read is answered, the last
/// publish click's result is open with its confirmation prepared, unless a
/// later hand-off or a later direct open replaced it. Failure messages name
/// only the seed, step, event and invariant.
#[gpui_kit::test]
fn publish_intents_keep_p1_through_seeded_sequences(cx: &mut gpui_kit::TestAppContext) {
    for seed in 1..=48u64 {
        with_results(cx, move |view, cx| {
            let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            // The model: the publish click still owed its confirmation, and
            // the result whose confirmation may be shown.
            let (mut owed, mut prepared): (Option<&str>, Option<&str>) = (None, None);
            let mut answered = Vec::new();
            for step in 0..40 {
                let result = if rng.below(2) == 0 {
                    "result-a"
                } else {
                    "result-b"
                };
                let event = match rng.below(6) {
                    0 | 1 => {
                        // Publish to PR…: Copilot shows the pane, which drops
                        // a shown confirmation, then hands the result over.
                        view.activate(cx);
                        view.inspect_with(result.into(), Some(review_pull(7)), cx);
                        (owed, prepared) = (Some(result), None);
                        "publish"
                    }
                    2 => {
                        view.activate(cx);
                        view.inspect_with(result.into(), None, cx);
                        (owed, prepared) = (None, None);
                        "hand-off open"
                    }
                    3 => {
                        // A direct open drops a shown confirmation. If it
                        // starts and is of the other result, it supersedes
                        // the read that owed the confirmation: the user chose
                        // another result. A queued hand-off still follows it.
                        let started = view.offline_reads.as_ref().unwrap().len();
                        view.open(result.into(), cx);
                        if view.offline_reads.as_ref().unwrap().len() > started
                            && owed.is_some_and(|owed| owed != result)
                        {
                            owed = None;
                        }
                        prepared = None;
                        "list open"
                    }
                    4 => "leave for GitHub",
                    _ => {
                        let reads = view.offline_reads.clone().unwrap();
                        let pending: Vec<_> = reads
                            .into_iter()
                            .filter(|read| !answered.contains(&read.0))
                            .collect();
                        if pending.is_empty() {
                            "no read to answer"
                        } else {
                            let read = pending[rng.below(pending.len() as u64) as usize].clone();
                            answered.push(read.0);
                            let before = view.publication.pending.is_some();
                            respond(view, read, cx);
                            if !before && view.publication.pending.is_some() {
                                prepared = owed.take();
                            }
                            "response"
                        }
                    }
                };
                let shown = view
                    .publication
                    .pending
                    .as_ref()
                    .map(|p| p.result_id.as_str());
                assert!(
                    shown.is_none() || shown == prepared,
                    "seed {seed} step {step} {event}: P1 a confirmation for a result not owed one"
                );
                assert!(
                    shown.is_none() || view.selected_id.as_deref() == shown,
                    "seed {seed} step {step} {event}: P1 a confirmation for a result not shown"
                );
            }
            // Answer the newest read until nothing is pending.
            for drain in 0..8 {
                if !view.detail_loading && view.pending_open().is_none() {
                    break;
                }
                let read = last_read(view);
                answered.push(read.0);
                let before = view.publication.pending.is_some();
                respond(view, read, cx);
                if !before && view.publication.pending.is_some() {
                    prepared = owed.take();
                }
                assert!(drain < 7, "seed {seed}: P1 reads never settled");
            }
            assert!(
                owed.is_none(),
                "seed {seed}: P1 the last publish click never got its confirmation"
            );
            let shown = view
                .publication
                .pending
                .as_ref()
                .map(|p| p.result_id.as_str());
            assert!(
                shown == prepared,
                "seed {seed}: P1 the settled confirmation is not the owed one"
            );
        });
    }
}
