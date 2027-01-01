use super::super::tests::{account, bookmark, setup, wait_for_write};
use super::*;
use buddy_core::github::{PullSummary, RepositoryRef};
use gpui_kit::{MouseButton, VisualTestContext, px};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
};

const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

fn target() -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), 7).unwrap()
}

fn summary(state: &str, i_approved: bool) -> PullSummary {
    PullSummary {
        target: target(),
        repo_full_name: Some("team/private".into()),
        repository_id: Some(101),
        title: "Listed fixture review".into(),
        author: "fixture-author".into(),
        author_avatar_url: None,
        body: None,
        state: state.into(),
        created_at: "2026-10-15T12:00:00Z".into(),
        updated_at: "2026-10-15T12:00:00Z".into(),
        merged_at: None,
        head_branch: "feature".into(),
        base_branch: "main".into(),
        head_sha: HEAD.into(),
        draft: false,
        i_approved,
        approval_count: Some(0),
        assignee_count: Some(0),
        labels: Vec::new(),
        review_decision: None,
        thread_count: 0,
        threads_resolved: Some(0),
        threads_unresolved: Some(0),
        changed_files: 1,
        assignees: Vec::new(),
        requested_reviewers: Vec::new(),
        latest_reviews: Vec::new(),
        commit_count: None,
        comment_count: None,
        closing_issues: Vec::new(),
    }
}

/// GitHub for one PR: its head read, then the write, which is accepted or
/// rejected as GitHub rejects approving your own PR.
#[derive(Default)]
struct Fixture {
    calls: Mutex<Vec<github::ApiRequest>>,
    reject: bool,
    /// The write's outcome is lost, as when the connection drops after it.
    unknown: bool,
}

impl github::Transport for Fixture {
    fn request<'a>(
        &'a self,
        _: &'a AccountScope,
        request: github::ApiRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>> + Send + 'a>,
    > {
        Box::pin(async move {
            self.calls.lock().unwrap().push(request.clone());
            if request.is_write && self.unknown {
                return Err(GitHubError::UnknownWriteResult);
            }
            let (status, body) = if request.is_write && self.reject {
                (
                    422,
                    serde_json::json!({"message":"Can not approve your own pull request"}),
                )
            } else if request.is_write && request.path.ends_with("/reviews") {
                let commit = request.body.as_ref().unwrap()["commit_id"].clone();
                (
                    200,
                    serde_json::json!({"id":302,"state":"APPROVED","commit_id":commit}),
                )
            } else if request.is_write {
                (201, serde_json::json!({"id":7}))
            } else {
                (
                    200,
                    serde_json::json!({"data":{"repository":{"pullRequest":{
                        "number":7,"title":"Listed fixture review","state":"OPEN","body":"",
                        "createdAt":"2026-10-15T12:00:00Z","updatedAt":"2026-10-15T12:00:00Z",
                        "mergedAt":null,"headRefName":"feature","baseRefName":"main",
                        "headRefOid":HEAD,"changedFiles":1,"isDraft":false,"reviewDecision":null,
                        "author":{"login":"fixture-author"},
                        "repository":{"nameWithOwner":"team/private"},
                        "latestOpinion":{"nodes":[]},"reviewThreads":{"totalCount":0},
                        "recentReviews":{"nodes":[],"pageInfo":{"hasPreviousPage":false}}
                    }}}}),
                )
            };
            Ok(github::ApiResponse {
                status,
                headers: BTreeMap::new(),
                body,
            })
        })
    }
}

fn shown(view: &mut GitHubView, rows: Vec<data::Row>) {
    view.data = Some(PageData {
        title: "Needs Review".into(),
        rows,
        ..Default::default()
    });
}

fn list_view(
    cx: &mut gpui_kit::TestAppContext,
    transport: Arc<Fixture>,
    pull: PullSummary,
) -> Entity<GitHubView> {
    let (_, entity) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.clients = GitHubClients::with_transport(transport);
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
                    shown(&mut view, vec![data::pull_row(account("First"), pull)]);
                    view
                })
            })
        }))
        .unwrap();
    entity
}

fn listed(view: &GitHubView) -> ListedPull {
    let row = &view.data.as_ref().unwrap().rows[0];
    view.listed(row).unwrap().clone()
}

/// The row's identity, as its open menu holds it.
fn row(view: &GitHubView) -> RowTarget {
    view.row_target(&listed(view)).unwrap()
}

fn writes(transport: &Fixture) -> Vec<github::ApiRequest> {
    transport
        .calls
        .lock()
        .unwrap()
        .iter()
        .filter(|call| call.is_write)
        .cloned()
        .collect()
}

fn labels(entries: &[MenuEntry]) -> Vec<(&str, bool)> {
    entries
        .iter()
        .map(|entry| (entry.label.as_str(), entry.enabled))
        .collect()
}

#[gpui_kit::test]
fn a_row_approves_its_listed_head_only_after_the_confirmation(cx: &mut gpui_kit::TestAppContext) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let pull = listed(view);
            assert_eq!(view.approve_control(&pull), ("Approve…", true));
            view.run_row_action(&row(view), RowAction::Approve, cx);
            // The PR page's confirmation, pinned to the head the list showed.
            match view.pending.as_ref().unwrap().action() {
                WriteAction::Approve { pull, head_sha } => {
                    assert_eq!(pull, &target());
                    assert_eq!(head_sha, HEAD);
                }
                other => panic!("unexpected {other:?}"),
            }
            assert!(view.pending_list.is_some());
            assert_eq!(
                view.approve_control(&pull),
                ("Approve…", false),
                "an open confirmation holds the row's other writes back"
            );
            assert!(
                transport.calls.lock().unwrap().is_empty(),
                "nothing is sent before confirming"
            );
            view.confirm(cx);
            assert_eq!(
                view.row_write(&pull),
                Some(&RowWrite::Running("Approving…"))
            );
        })
    });
    wait_for_write(cx, &view);
    let sent = writes(&transport);
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].path, "/repos/team/private/pulls/7/reviews");
    let body = sent[0].body.as_ref().unwrap();
    assert_eq!(body["event"], "APPROVE");
    assert_eq!(body["commit_id"], HEAD);
    // The head is read again before approving, as from the PR page.
    assert!(
        transport
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|call| !call.is_write
                && call.body.as_ref().is_some_and(|body| body["query"]
                    .as_str()
                    .is_some_and(|query| query.contains("NativePull("))))
    );
    cx.update(|cx| {
        let view = view.read(cx);
        let pull = listed(view);
        assert!(pull.i_approved, "the row is marked approved, as Electron's");
        assert_eq!(view.approve_control(&pull), ("Approved", false));
        assert_eq!(
            view.row_write(&pull),
            Some(&RowWrite::Done("Commit approved"))
        );
        assert_eq!(
            labels(&view.menu_entries(&pull))[3],
            ("Already Approved", false)
        );
        assert!(view.pending.is_none() && view.pending_list.is_none());
    });
}

#[gpui_kit::test]
fn a_rejected_row_approval_is_shown_on_its_row_and_leaves_it_unapproved(
    cx: &mut gpui_kit::TestAppContext,
) {
    let transport = Arc::new(Fixture {
        reject: true,
        ..Default::default()
    });
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&row(view), RowAction::Approve, cx);
            view.confirm(cx);
        })
    });
    wait_for_write(cx, &view);
    assert_eq!(writes(&transport).len(), 1);
    cx.update(|cx| {
        let view = view.read(cx);
        let pull = listed(view);
        assert!(!pull.i_approved);
        assert_eq!(
            view.row_write(&pull),
            Some(&RowWrite::Failed(GitHubError::Rejected.to_string()))
        );
        assert_eq!(view.approve_control(&pull), ("Approve…", true));
        // The outcome is the row's; the page status is not reused for it.
        assert!(view.status.is_none());
    });
}

#[gpui_kit::test]
fn a_row_confirmation_is_refused_once_its_list_is_read_again(cx: &mut gpui_kit::TestAppContext) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let pull = listed(view);
            view.run_row_action(&row(view), RowAction::Approve, cx);
            // A newer read of the list: the reviewed row may no longer be shown.
            view.selection.begin();
            view.confirm(cx);
            assert_eq!(
                view.status.as_deref(),
                Some(GitHubError::StaleConfirmation.to_string().as_str())
            );
            assert!(!view.write_busy);
            assert!(view.row_write(&pull).is_none());
        })
    });
    cx.run_until_parked();
    assert!(transport.calls.lock().unwrap().is_empty());
}

#[gpui_kit::test]
fn a_page_confirmation_after_a_row_one_is_confirmed_as_a_page_write(
    cx: &mut gpui_kit::TestAppContext,
) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport, summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&row(view), RowAction::RequestCopilot, cx);
            assert!(view.pending_list.is_some());
            view.navigate(Route::Pull(target(), PullTab::Conversation), cx);
            assert!(view.pending.is_none());
            view.prepare(
                WriteAction::Approve {
                    pull: target(),
                    head_sha: HEAD.into(),
                },
                cx,
            );
            assert!(view.pending.is_some());
            assert!(
                view.pending_list.is_none(),
                "a page write is never checked against an earlier list"
            );
            // Row actions belong to the PR lists only.
            assert!(
                view.listed(&data::pull_row(account("First"), summary("OPEN", false)))
                    .is_none()
            );
            view.prepare_listed(
                account("First"),
                WriteAction::RequestCopilot { pull: target() },
                cx,
            );
            assert!(view.pending_list.is_none());
        })
    });
}

#[gpui_kit::test]
fn the_row_menu_has_electrons_entries_in_order_with_their_conditions(
    cx: &mut gpui_kit::TestAppContext,
) {
    let view = list_view(cx, Arc::new(Fixture::default()), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let pull = listed(view);
            // Bookmarks are not loaded yet: the repository page disables its control too.
            assert_eq!(
                labels(&view.menu_entries(&pull)),
                vec![
                    ("Request AI Review…", true),
                    ("Request Copilot Review…", true),
                    ("No Unresolved Comments", false),
                    ("Approve…", true),
                    ("Copy Link", true),
                    ("Bookmark private", false),
                ]
            );
            view.bookmarks = Some(vec![bookmark("team", "other")]);
            assert_eq!(
                labels(&view.menu_entries(&pull))[5],
                ("Bookmark private", true)
            );
            view.bookmarks = Some(vec![bookmark("team", "private")]);
            assert_eq!(
                labels(&view.menu_entries(&pull))[5],
                ("Unbookmark private", true)
            );

            let approved = ListedPull {
                i_approved: true,
                ..pull.clone()
            };
            assert_eq!(
                labels(&view.menu_entries(&approved))[3],
                ("Already Approved", false)
            );
            // As on the PR page, a merged or closed PR offers no review writes.
            let merged = ListedPull {
                open: false,
                ..pull.clone()
            };
            assert_eq!(
                labels(&view.menu_entries(&merged)),
                vec![
                    ("Request AI Review…", true),
                    ("Request Copilot Review…", false),
                    ("No Unresolved Comments", false),
                    ("Approve…", false),
                    ("Copy Link", true),
                    ("Unbookmark private", true),
                ]
            );
            assert_eq!(view.approve_control(&merged), ("Approve…", false));
            // The card has the button; Electron's list view has only the menu.
            assert_eq!(view.row_approve(&pull), Some(("Approve…", true)));
            view.view_mode = ViewMode::List;
            assert_eq!(view.row_approve(&pull), None);
            assert_eq!(labels(&view.menu_entries(&pull))[3], ("Approve…", true));
            view.view_mode = ViewMode::Card;
            // A disabled entry does nothing even when reached directly.
            shown(
                view,
                vec![data::pull_row(account("First"), summary("MERGED", false))],
            );
            view.run_row_action(&row(view), RowAction::Approve, cx);
            assert!(view.pending.is_none());
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );

            view.write_busy = true;
            let entries = view.menu_entries(&pull);
            let busy = labels(&entries);
            assert_eq!(busy[1], ("Request Copilot Review…", false));
            assert_eq!(busy[3], ("Approve…", false));
            assert_eq!(busy[5], ("Unbookmark private", false));
            view.write_busy = false;
        })
    });
}

#[gpui_kit::test]
fn copy_link_puts_the_pull_requests_address_on_the_clipboard(cx: &mut gpui_kit::TestAppContext) {
    let view = list_view(cx, Arc::new(Fixture::default()), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&row(view), RowAction::CopyLink, cx);
            assert_eq!(
                view.status.as_deref(),
                Some("Link copied · team/private #7")
            );
        });
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("https://github.com/team/private/pull/7".into())
        );
    });
}

#[gpui_kit::test]
fn request_copilot_review_from_the_menu_confirms_then_requests_the_bot(
    cx: &mut gpui_kit::TestAppContext,
) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&row(view), RowAction::RequestCopilot, cx);
            assert!(matches!(
                view.pending.as_ref().unwrap().action(),
                WriteAction::RequestCopilot { .. }
            ));
            assert!(writes(&transport).is_empty());
            view.confirm(cx);
        })
    });
    wait_for_write(cx, &view);
    let sent = writes(&transport);
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].path,
        "/repos/team/private/pulls/7/requested_reviewers"
    );
    assert_eq!(
        sent[0].body.as_ref().unwrap()["reviewers"][0],
        "copilot-pull-request-reviewer[bot]"
    );
    cx.update(|cx| {
        let view = view.read(cx);
        let pull = listed(view);
        assert_eq!(
            view.row_write(&pull),
            Some(&RowWrite::Done("Copilot review requested"))
        );
        assert!(!pull.i_approved);
    });
}

#[gpui_kit::test]
fn another_accounts_row_write_never_marks_the_shown_list(cx: &mut gpui_kit::TestAppContext) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport, summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&row(view), RowAction::Approve, cx);
            view.confirm(cx);
            // Another account's list shows the same PR before the write ends.
            view.change_account(Some(account("Second")), cx);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("Second"), summary("OPEN", false))],
            );
        })
    });
    wait_for_write(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let pull = listed(view);
            assert!(!pull.i_approved);
            assert!(view.row_write(&pull).is_none());
            // The first account's row keeps its outcome.
            view.change_account(Some(account("First")), cx);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            assert_eq!(
                view.row_write(&listed(view)),
                Some(&RowWrite::Done("Commit approved"))
            );
        })
    });
}

#[gpui_kit::test]
fn right_clicking_a_row_opens_its_menu_and_request_ai_review_hands_it_over(
    cx: &mut gpui_kit::TestAppContext,
) {
    cx.update(setup);
    let (window, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.clients = GitHubClients::with_transport(Arc::new(Fixture::default()));
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
                    shown(
                        &mut view,
                        vec![data::pull_row(account("First"), summary("OPEN", false))],
                    );
                    view
                })
            })
        }))
        .unwrap();
    let handed = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let handed = handed.clone();
        cx.subscribe(&view, move |_, event: &GitHubEvent, _| {
            if let GitHubEvent::PrepareAssistantReview(_, pull) = event {
                handed.borrow_mut().push(pull.clone());
            }
        })
        .detach();
    });
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let row = visual.debug_bounds("github-item-row-0").unwrap();
    let press = row.origin + gpui_kit::point(px(40.), px(10.));
    visual.simulate_mouse_down(press, MouseButton::Right, Default::default());
    visual.simulate_mouse_up(press, MouseButton::Right, Default::default());
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    // The first entry, inside the menu's padding at the press.
    let item = press + gpui_kit::point(px(30.), px(17.));
    visual.simulate_mouse_move(item, None, Default::default());
    visual.simulate_click(item, Default::default());
    visual.run_until_parked();
    assert_eq!(*handed.borrow(), vec![target()]);
}

/// A successful forced read of the shown route, as its Refresh button gives.
fn forced_reload(view: &mut GitHubView) {
    let request = LoadContext {
        ticket: view.selection.begin().unwrap(),
        force: true,
        more: false,
        write_key: view.current_write_key(),
        can_unlock: true,
    };
    view.receive_load(request, Ok(PageData::default()));
}

/// Whether the row offers its GitHub writes, through every way to start one.
fn row_writes_enabled(view: &mut GitHubView, cx: &mut Context<GitHubView>) -> bool {
    let pull = listed(view);
    let entries = view.menu_entries(&pull);
    let approve = view.approve_control(&pull).1;
    assert_eq!(entries[1].enabled, approve, "Copilot follows Approve");
    assert_eq!(entries[3].enabled, approve, "the menu follows the button");
    assert_eq!(view.row_locked(&pull).is_none(), approve);
    view.prepare_listed(
        pull.account.clone(),
        WriteAction::RequestCopilot { pull: target() },
        cx,
    );
    let prepared = view.pending.take().is_some();
    view.pending_list = None;
    assert_eq!(prepared, approve, "the last guard agrees with the controls");
    approve
}

/// Run a row write to its end, then check that only the PR page's recovery,
/// a forced read of the PR's Reviews tab, lets the row write again.
fn assert_locked_until_the_reviews_tab_is_reloaded(
    cx: &mut gpui_kit::TestAppContext,
    transport: Fixture,
    action: RowAction,
    outcome: RowWrite,
) {
    let transport = Arc::new(transport);
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&row(view), action, cx);
            view.confirm(cx);
        })
    });
    wait_for_write(cx, &view);
    assert_eq!(writes(&transport).len(), 1);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let pull = listed(view);
            assert!(!pull.i_approved);
            assert_eq!(view.row_write(&pull), Some(&outcome));
            assert_eq!(view.row_locked(&pull), Some(ROW_LOCKED));
            assert_eq!(view.approve_control(&pull), ("Approve…", false));
            assert!(!row_writes_enabled(view, cx));
            // Reached directly, the entries still send nothing.
            view.run_row_action(&row(view), RowAction::Approve, cx);
            view.run_row_action(&row(view), RowAction::RequestCopilot, cx);
            assert!(view.pending.is_none());

            // Reloading the list cannot tell whether the write landed.
            forced_reload(view);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            assert!(!row_writes_enabled(view, cx));
            // Nor can the PR's conversation: the page keeps its lock too.
            view.navigate(Route::Pull(target(), PullTab::Conversation), cx);
            assert!(view.must_reload);
            forced_reload(view);
            assert!(view.must_reload);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            assert!(!row_writes_enabled(view, cx));

            // The Reviews tab shows the approval or request: it unlocks both.
            view.navigate(Route::Pull(target(), PullTab::Reviews), cx);
            forced_reload(view);
            assert!(!view.must_reload);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            assert!(row_writes_enabled(view, cx));
        })
    });
    cx.run_until_parked();
    assert_eq!(writes(&transport).len(), 1, "nothing was sent again");
}

#[gpui_kit::test]
fn an_uncertain_row_approval_locks_the_rows_writes_until_the_reviews_tab_is_reloaded(
    cx: &mut gpui_kit::TestAppContext,
) {
    assert_locked_until_the_reviews_tab_is_reloaded(
        cx,
        Fixture {
            unknown: true,
            ..Default::default()
        },
        RowAction::Approve,
        RowWrite::Failed(GitHubError::UnknownWriteResult.to_string()),
    );
}

#[gpui_kit::test]
fn an_uncertain_row_copilot_request_locks_the_rows_writes_until_the_reviews_tab_is_reloaded(
    cx: &mut gpui_kit::TestAppContext,
) {
    assert_locked_until_the_reviews_tab_is_reloaded(
        cx,
        Fixture {
            unknown: true,
            ..Default::default()
        },
        RowAction::RequestCopilot,
        RowWrite::Failed(GitHubError::UnknownWriteResult.to_string()),
    );
}

#[gpui_kit::test]
fn a_requested_copilot_review_locks_the_rows_writes_until_the_reviews_tab_is_reloaded(
    cx: &mut gpui_kit::TestAppContext,
) {
    // The request leaves the PR unapproved, so only the lock holds Copilot back.
    assert_locked_until_the_reviews_tab_is_reloaded(
        cx,
        Fixture::default(),
        RowAction::RequestCopilot,
        RowWrite::Done("Copilot review requested"),
    );
}

#[gpui_kit::test]
fn a_write_locked_on_the_pr_page_is_honoured_by_its_list_row(cx: &mut gpui_kit::TestAppContext) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(Route::Pull(target(), PullTab::Reviews), cx);
            view.prepare(
                WriteAction::Approve {
                    pull: target(),
                    head_sha: HEAD.into(),
                },
                cx,
            );
            view.confirm(cx);
        })
    });
    wait_for_write(cx, &view);
    assert_eq!(writes(&transport).len(), 1);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert!(view.must_reload);
            // Back on the list, read before the approval: the row still shows
            // the PR unapproved, and only the lock holds its writes back.
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            let pull = listed(view);
            assert!(!pull.i_approved);
            assert!(view.row_write(&pull).is_none(), "the write was the page's");
            assert!(!row_writes_enabled(view, cx));
            view.run_row_action(&row(view), RowAction::Approve, cx);
            assert!(view.pending.is_none());
            // Another account's list is not held back by this account's lock.
            view.change_account(Some(account("Second")), cx);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("Second"), summary("OPEN", false))],
            );
            assert!(row_writes_enabled(view, cx));
            view.change_account(Some(account("First")), cx);
            view.navigate(Route::Pull(target(), PullTab::Reviews), cx);
            forced_reload(view);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            assert!(row_writes_enabled(view, cx));
        })
    });
}

#[gpui_kit::test]
fn an_open_menu_acts_on_the_row_as_the_list_shows_it_now(cx: &mut gpui_kit::TestAppContext) {
    let transport = Arc::new(Fixture::default());
    let view = list_view(cx, transport.clone(), summary("OPEN", false));
    let handed = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let handed = handed.clone();
        cx.subscribe(&view, move |_, event: &GitHubEvent, _| {
            if let GitHubEvent::PrepareAssistantReview(client, pull) = event {
                handed
                    .borrow_mut()
                    .push((client.account.clone(), pull.clone()));
            }
        })
        .detach();
    });
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            // The menu opened on this row; the list is read again before a click.
            let open = row(view);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", true))],
            );
            view.run_row_action(&open, RowAction::Approve, cx);
            assert!(view.pending.is_none(), "approved since the menu opened");
            shown(
                view,
                vec![data::pull_row(account("First"), summary("MERGED", false))],
            );
            view.run_row_action(&open, RowAction::RequestCopilot, cx);
            assert!(view.pending.is_none(), "merged since the menu opened");
            // A newer head is the one approved.
            let newer = "1111111111111111111111111111111111111111";
            shown(
                view,
                vec![data::pull_row(
                    account("First"),
                    PullSummary {
                        head_sha: newer.into(),
                        ..summary("OPEN", false)
                    },
                )],
            );
            view.run_row_action(&open, RowAction::Approve, cx);
            match view.pending.take().unwrap().action() {
                WriteAction::Approve { head_sha, .. } => assert_eq!(head_sha, newer),
                other => panic!("unexpected {other:?}"),
            }
            view.pending_list = None;
            // Gone from the list: nothing is done, and the row says why.
            shown(view, Vec::new());
            view.run_row_action(&open, RowAction::CopyLink, cx);
            assert_eq!(
                view.status.as_deref(),
                Some("This pull request is no longer in the shown list.")
            );
            // Another account's list holds the same PR: the menu is refused,
            // so the AI review never pairs this PR with that account.
            view.change_account(Some(account("Second")), cx);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("Second"), summary("OPEN", false))],
            );
            view.status = None;
            for action in [RowAction::AiReview, RowAction::Approve, RowAction::Bookmark] {
                view.run_row_action(&open, action, cx);
            }
            assert!(view.pending.is_none());
            assert!(view.status.is_some());
            // The PR's page is no list: its rows' menus no longer act.
            view.change_account(Some(account("First")), cx);
            view.navigate(Route::Pull(target(), PullTab::Conversation), cx);
            view.status = None;
            view.run_row_action(&open, RowAction::AiReview, cx);
            assert!(view.status.is_some());
            // Shown again for its own account, it acts.
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            shown(
                view,
                vec![data::pull_row(account("First"), summary("OPEN", false))],
            );
            view.run_row_action(&open, RowAction::AiReview, cx);
        })
    });
    cx.run_until_parked();
    assert_eq!(*handed.borrow(), vec![(account("First"), target())]);
    assert!(writes(&transport).is_empty());
}

struct MultiAccountActionFixture {
    calls: Mutex<Vec<(String, github::ApiRequest)>>,
    first_search_gate: Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
    release_first_search: Mutex<Option<futures::channel::oneshot::Sender<()>>>,
}

impl MultiAccountActionFixture {
    fn pr_node(
        repo: &str,
        number: u64,
        title: &str,
        head: &str,
        approved: bool,
    ) -> serde_json::Value {
        serde_json::json!({
            "number": number,
            "title": title,
            "state": "OPEN",
            "createdAt": "2026-10-15T12:00:00Z",
            "updatedAt": format!("2026-10-15T12:0{number}:00Z"),
            "mergedAt": null,
            "headRefName": "feature",
            "baseRefName": "main",
            "headRefOid": head,
            "changedFiles": 1,
            "isDraft": false,
            "reviewDecision": if approved { "APPROVED" } else { "REVIEW_REQUIRED" },
            "author": {"login": "fixture-author"},
            "repository": {"nameWithOwner": repo, "databaseId": 100 + number},
            "latestOpinion": {"nodes": if approved { vec![serde_json::json!({"state": "APPROVED"})] } else { vec![] }},
            "reviewThreads": {"totalCount": 1}
        })
    }
}

impl github::Transport for MultiAccountActionFixture {
    fn request<'a>(
        &'a self,
        account: &'a AccountScope,
        request: github::ApiRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>> + Send + 'a>,
    > {
        Box::pin(async move {
            let username = account.username().to_string();
            let query = request
                .body
                .as_ref()
                .and_then(|body| body["query"].as_str())
                .unwrap_or("")
                .to_string();
            let is_pull_search = query.contains("NativePullRequests");
            if is_pull_search && username.eq_ignore_ascii_case("First") {
                let gate = self.first_search_gate.lock().unwrap().take();
                if let Some(rx) = gate {
                    let _ = rx.await;
                }
            }
            self.calls
                .lock()
                .unwrap()
                .push((username.clone(), request.clone()));
            if is_pull_search
                && username.eq_ignore_ascii_case("Second")
                && let Some(tx) = self.release_first_search.lock().unwrap().take()
            {
                let _ = tx.send(());
            }

            if request.path.starts_with("/users/") {
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({"type": "Organization"}),
                });
            }
            if query.contains("NativePullRequests") {
                let nodes = if username.eq_ignore_ascii_case("First") {
                    vec![
                        Self::pr_node("team/shared", 7, "Shared PR", HEAD, false),
                        Self::pr_node(
                            "team/alpha",
                            1,
                            "First only PR",
                            "1111111111111111111111111111111111111111",
                            false,
                        ),
                    ]
                } else {
                    vec![
                        // Duplicate PR #7 with different viewer approval state (true vs First's false).
                        Self::pr_node("team/shared", 7, "Shared PR", HEAD, true),
                        Self::pr_node(
                            "team/beta",
                            2,
                            "Second only PR",
                            "2222222222222222222222222222222222222222",
                            false,
                        ),
                    ]
                };
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "search": {
                                "issueCount": nodes.len(),
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": nodes
                            }
                        }
                    }),
                });
            }
            if query.contains("NativeAddressThreads") {
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "repository": {
                                "pullRequest": {
                                    "headRefOid": HEAD,
                                    "reviewThreads": {
                                        "pageInfo": {"hasNextPage": false, "endCursor": null},
                                        "nodes": [{
                                            "id": "PRRT_shared_7",
                                            "isResolved": false,
                                            "isOutdated": false,
                                            "path": "src/lib.rs",
                                            "line": 12
                                        }]
                                    }
                                }
                            }
                        }
                    }),
                });
            }
            if query.contains("NativeAddressThreadComments") {
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({
                        "data": {
                            "node": {
                                "id": "PRRT_shared_7",
                                "isResolved": false,
                                "pullRequest": {
                                    "number": 7,
                                    "headRefOid": HEAD,
                                    "repository": {"nameWithOwner": "team/shared"}
                                },
                                "comments": {
                                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                                    "nodes": [{
                                        "author": {"login": "reviewer"},
                                        "body": "Please clarify this branch.",
                                        "diffHunk": "@@ -10,2 +10,3 @@"
                                    }]
                                }
                            }
                        }
                    }),
                });
            }
            if request.is_write && request.path.ends_with("/reviews") {
                let commit = request.body.as_ref().unwrap()["commit_id"].clone();
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({"id": 302, "state": "APPROVED", "commit_id": commit}),
                });
            }
            if request.is_write && request.path.ends_with("/requested_reviewers") {
                return Ok(github::ApiResponse {
                    status: 201,
                    headers: BTreeMap::new(),
                    body: serde_json::json!({"id": 2}),
                });
            }
            if request.path.ends_with("/issues/2/comments")
                || request.path.ends_with("/issues/7/comments")
            {
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!([]),
                });
            }
            if request.path.ends_with("/pulls/2/reviews")
                || request.path.ends_with("/pulls/7/reviews")
            {
                return Ok(github::ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: serde_json::json!([]),
                });
            }
            // Pull detail / head read GraphQL query
            let number = request
                .body
                .as_ref()
                .and_then(|body| body["variables"]["number"].as_u64())
                .unwrap_or(7);
            let (repo, head) = if number == 2 {
                ("team/beta", "2222222222222222222222222222222222222222")
            } else {
                ("team/shared", HEAD)
            };
            Ok(github::ApiResponse {
                status: 200,
                headers: BTreeMap::new(),
                body: serde_json::json!({
                    "data": {
                        "repository": {
                            "pullRequest": {
                                "number": number,
                                "title": format!("PR #{number}"),
                                "state": "OPEN",
                                "body": "Body",
                                "createdAt": "2026-10-15T12:00:00Z",
                                "updatedAt": "2026-10-15T12:05:00Z",
                                "mergedAt": null,
                                "headRefName": "feature",
                                "baseRefName": "main",
                                "headRefOid": head,
                                "changedFiles": 1,
                                "isDraft": false,
                                "reviewDecision": null,
                                "author": {"login": "fixture-author"},
                                "repository": {"nameWithOwner": repo, "databaseId": 100 + number},
                                "latestOpinion": {"nodes": []},
                                "reviewThreads": {"totalCount": 1},
                                "recentReviews": {"nodes": [], "pageInfo": {"hasPreviousPage": false}}
                            }
                        }
                    }
                }),
            })
        })
    }
}

#[gpui_kit::test]
fn multi_account_merged_list_binds_every_action_and_detail_to_the_winning_source_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (release_tx, first_gate_rx) = futures::channel::oneshot::channel();
    let transport = Arc::new(MultiAccountActionFixture {
        calls: Mutex::new(Vec::new()),
        first_search_gate: Mutex::new(Some(first_gate_rx)),
        release_first_search: Mutex::new(Some(release_tx)),
    });
    let fixture = transport.clone();
    let (_, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.skip_preference_sync = true;
                    view.clients = GitHubClients::with_transport(fixture);
                    // Select Second as the org-browsing account pill BEFORE loading MyPrs so
                    // First's rows must never fall back to self.account (Second).
                    view.change_account(Some(account("Second")), cx);
                    view.set_active(true, cx);
                    view
                })
            })
        }))
        .unwrap();

    let ai_reviews = Rc::new(RefCell::new(Vec::new()));
    let prompts = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let ai_reviews = ai_reviews.clone();
        let prompts = prompts.clone();
        cx.subscribe(&view, move |_, event: &GitHubEvent, _| match event {
            GitHubEvent::PrepareAssistantReview(client, pull) => {
                ai_reviews
                    .borrow_mut()
                    .push((client.account.clone(), pull.clone()));
            }
            GitHubEvent::SendAssistantPrompt(prompt) => {
                prompts.borrow_mut().push(prompt.account.clone());
            }
            _ => {}
        })
        .detach();
    });

    cx.run_until_parked();

    {
        let calls = transport.calls.lock().unwrap();
        let second_search_idx = calls
            .iter()
            .position(|(acct, req)| {
                acct == "Second"
                    && req
                        .body
                        .as_ref()
                        .and_then(|b| b["query"].as_str())
                        .is_some_and(|q| q.contains("NativePullRequests"))
            })
            .expect("Second pull search recorded");
        let first_search_idx = calls
            .iter()
            .position(|(acct, req)| {
                acct == "First"
                    && req
                        .body
                        .as_ref()
                        .and_then(|b| b["query"].as_str())
                        .is_some_and(|q| q.contains("NativePullRequests"))
            })
            .expect("First pull search recorded");
        assert!(
            second_search_idx < first_search_idx,
            "Second must complete its pull search before First to prove configured-order dedup"
        );
    }

    let (pr7_target, pr2_target, pr2_route) = cx.update(|cx| {
        let view_ref = view.read(cx);
        let rows = &view_ref.data.as_ref().expect("merged PR list loaded").rows;
        assert_eq!(rows.len(), 3, "two accounts merged without duplicate #7");
        let pr7 = rows
            .iter()
            .find_map(|r| r.listed.as_ref().filter(|l| l.target.number == 7))
            .expect("shared PR #7 present");
        assert_eq!(
            pr7.account,
            account("First"),
            "configured account First wins duplicate PR #7 despite slower response"
        );
        assert!(
            !pr7.i_approved,
            "winning PR #7 retains First's unapproved state, never Second's approval"
        );
        let pr2_row = rows
            .iter()
            .find(|r| r.listed.as_ref().is_some_and(|l| l.target.number == 2))
            .expect("Second-only PR #2 present");
        let pr2 = pr2_row.listed.as_ref().unwrap();
        assert_eq!(pr2.account, account("Second"));

        // J6 privacy: multi-account merged PR list withholds page details from assistant context.
        let ctx = view_ref.assistant_context();
        assert!(ctx.multi_account);
        assert!(ctx.details.is_empty());
        assert!(ctx.preamble_for("First").is_err());

        (
            view_ref.row_target(pr7).unwrap(),
            view_ref.row_target(pr2).unwrap(),
            pr2_row.route.clone().unwrap(),
        )
    });

    // 1. Request AI Review on #7 (First) while self.account == Second.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&pr7_target, RowAction::AiReview, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        *ai_reviews.borrow(),
        vec![(
            account("First"),
            PullRef::new(RepositoryRef::parse("team/shared").unwrap(), 7).unwrap()
        )]
    );

    // 2. Address Unresolved Comments on #7 (First) while self.account == Second.
    let before_address = transport.calls.lock().unwrap().len();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&pr7_target, RowAction::AddressComments, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(*prompts.borrow(), vec![Some("First".to_string())]);
    let address_calls: Vec<_> = transport.calls.lock().unwrap()[before_address..].to_vec();
    assert!(
        address_calls.len() >= 2 && address_calls.iter().all(|(acct, _)| acct == "First"),
        "Address Unresolved Comments must read threads strictly as First: {address_calls:?}"
    );

    // 3. Approve #7 (First) while self.account == Second.
    let before_approve = transport.calls.lock().unwrap().len();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_row_action(&pr7_target, RowAction::Approve, cx);
            assert_eq!(
                view.pending.as_ref().expect("approve pending").account(),
                &account("First")
            );
            view.confirm(cx);
        });
    });
    wait_for_write(cx, &view);
    let approve_calls: Vec<_> = transport.calls.lock().unwrap()[before_approve..].to_vec();
    assert!(
        approve_calls
            .iter()
            .any(|(acct, req)| acct == "First" && req.is_write && req.path.ends_with("/reviews")),
        "Approve write must run as First"
    );
    assert!(
        approve_calls.iter().all(|(acct, _)| acct == "First"),
        "no request during First's approval may use Second: {approve_calls:?}"
    );
    cx.update(|cx| {
        let rows = &view.read(cx).data.as_ref().unwrap().rows;
        let pr7 = rows
            .iter()
            .find_map(|r| r.listed.as_ref().filter(|l| l.target.number == 7))
            .unwrap();
        let pr2 = rows
            .iter()
            .find_map(|r| r.listed.as_ref().filter(|l| l.target.number == 2))
            .unwrap();
        assert!(pr7.i_approved, "First's row is marked approved");
        assert!(!pr2.i_approved, "Second's row remains unapproved");
    });

    // 4. Switch org-browsing selector to First, then Request Copilot Review on #2 (Second).
    let before_copilot = transport.calls.lock().unwrap().len();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.account = Some(account("First"));
            view.run_row_action(&pr2_target, RowAction::RequestCopilot, cx);
            assert_eq!(
                view.pending.as_ref().expect("copilot pending").account(),
                &account("Second")
            );
            view.confirm(cx);
        });
    });
    wait_for_write(cx, &view);
    let copilot_calls: Vec<_> = transport.calls.lock().unwrap()[before_copilot..].to_vec();
    assert!(
        copilot_calls.iter().any(|(acct, req)| {
            acct == "Second" && req.is_write && req.path.ends_with("/requested_reviewers")
        }),
        "Request Copilot Review write must run as Second"
    );
    assert!(
        copilot_calls.iter().all(|(acct, _)| acct == "Second"),
        "no request during Second's Copilot review request may use First: {copilot_calls:?}"
    );

    // 5. Open PR #2 detail while self.account == First: switches to Second and loads as Second.
    let before_detail = transport.calls.lock().unwrap().len();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            assert_eq!(view.account, Some(account("First")));
            view.open_in_account_with(Some(account("Second")), pr2_route.clone(), cx, |_, _| {});
            assert_eq!(view.account, Some(account("Second")));
            assert_eq!(view.route, pr2_route);
        });
    });
    cx.run_until_parked();
    let detail_calls: Vec<_> = transport.calls.lock().unwrap()[before_detail..].to_vec();
    assert!(
        !detail_calls.is_empty() && detail_calls.iter().all(|(acct, _)| acct == "Second"),
        "PR #2 detail must load strictly as Second: {detail_calls:?}"
    );

    // 6. Stale confirmation rejected when source account is removed before confirm.
    let before_stale = transport.calls.lock().unwrap().len();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(Route::Pulls(PrMode::MyPrs), cx);
        });
    });
    cx.run_until_parked();
    cx.update(|cx| {
        let mut config = Settings::global(cx).config.clone();
        config.github.accounts.retain(|a| a.username == "First");
        Settings::replace(cx, config);
        view.update(cx, |view, cx| {
            // Prepare while Second was still in configured_accounts, then remove Second before confirm.
            let pr2_row = view
                .data
                .as_ref()
                .unwrap()
                .rows
                .iter()
                .find_map(|r| r.listed.as_ref().filter(|l| l.target.number == 2))
                .cloned()
                .unwrap();
            let target = view.row_target(&pr2_row).unwrap();
            // Unlock PR #2 write lock just to test the removed-account confirmation guard.
            view.write_locks.clear();
            view.run_row_action(&target, RowAction::Approve, cx);
            assert!(view.pending.is_some());
            view.configured_accounts.retain(|a| a.username() == "First");
            let calls_before_confirm = transport.calls.lock().unwrap().len();
            view.confirm(cx);
            assert_eq!(
                view.status.as_deref(),
                Some(GitHubError::StaleConfirmation.to_string().as_str())
            );
            assert_eq!(
                transport.calls.lock().unwrap().len(),
                calls_before_confirm,
                "stale confirmation after account removal must send zero requests"
            );
        });
    });
    let _ = before_stale;
}
