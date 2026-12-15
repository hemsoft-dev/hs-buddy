use super::super::tests::{account, setup};
use super::*;
use crate::ralph_view::Handoff;
use buddy_core::github::IssueSummary;
use gpui_kit::{MouseButton, VisualTestContext, px};
use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

fn repo() -> RepositoryRef {
    RepositoryRef::parse("team/private").unwrap()
}

fn summary(state: &str) -> IssueSummary {
    IssueSummary {
        id: Some(9012),
        repository: repo(),
        number: 12,
        title: "Crash on save".into(),
        state: state.into(),
        author: "fixture-author".into(),
        created_at: "2026-10-15T12:00:00Z".into(),
        updated_at: "2026-10-15T12:00:00Z".into(),
        labels: Vec::new(),
        label_details: Vec::new(),
        assignees: Vec::new(),
        comment_count: 0,
    }
}

fn shown(view: &mut GitHubView, rows: Vec<data::Row>) {
    view.data = Some(PageData {
        title: "Open issues".into(),
        rows,
        ..Default::default()
    });
}

/// Issue 12's body, which the form must show before Launch.
const BODY: &str = "Saving a draft crashes.\n\nSteps: open a draft, press save.";

/// GitHub for issue 12: its read, or a failure. Records who asked for what.
#[derive(Default)]
struct IssueApi {
    calls: std::sync::Mutex<Vec<(String, String)>>,
    fail: bool,
    /// Optional replacement issue ID to simulate a same-slug replacement repository.
    issue_id_override: Option<u64>,
}

impl github::Transport for IssueApi {
    fn request<'a>(
        &'a self,
        account: &'a AccountScope,
        request: github::ApiRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<github::ApiResponse, GitHubError>> + Send + 'a>,
    > {
        Box::pin(async move {
            assert!(!request.is_write, "the issue menu wrote to GitHub");
            self.calls
                .lock()
                .unwrap()
                .push((account.username().to_owned(), request.path.clone()));
            let returned_issue_id = self.issue_id_override.unwrap_or(9012);
            let (status, body) = if self.fail {
                (404, serde_json::json!({"message": "Not Found"}))
            } else if request.path == "/graphql" {
                (
                    200,
                    serde_json::json!({
                        "data": {
                            "repository": {
                                "databaseId": 42,
                                "nameWithOwner": "team/private",
                                "issue": { "databaseId": returned_issue_id }
                            }
                        }
                    }),
                )
            } else {
                (
                    200,
                    serde_json::json!({
                        "id": returned_issue_id,
                        "number": 12, "title": "Crash on save", "state": "open", "body": BODY,
                        "repository_url": "https://api.github.com/repos/team/private",
                        "user": {"login": "fixture-author"},
                        "created_at": "2026-10-15T12:00:00Z", "updated_at": "2026-10-15T12:00:00Z",
                        "labels": [], "assignees": [], "comments": 0
                    }),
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

/// The open issues list of team/private for account First, whose
/// organization has a repository root.
fn issue_view(cx: &mut gpui_kit::TestAppContext, state: &str) -> Entity<GitHubView> {
    issue_window(cx, state, Arc::new(IssueApi::default())).1
}

fn issue_window(
    cx: &mut gpui_kit::TestAppContext,
    state: &str,
    api: Arc<IssueApi>,
) -> (gpui_kit::AnyWindowHandle, Entity<GitHubView>) {
    let state = state.to_string();
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            setup(cx);
            let mut config = Settings::global(cx).config.clone();
            config.github.accounts[0].repo_root = Some("/code/team".into());
            cx.set_global(Settings::new(config));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            let row = data::issue_row(&repo(), summary(&state));
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                cx.new(|cx| {
                    let mut view = GitHubView::new(window, cx);
                    view.clients = GitHubClients::with_transport(api);
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Repository(repo(), RepoTab::Issues), cx);
                    shown(&mut view, vec![row]);
                    view
                })
            })
        }))
        .unwrap()
}

fn calls(api: &IssueApi) -> Vec<(String, String)> {
    api.calls.lock().unwrap().clone()
}

fn listed(view: &GitHubView) -> ListedIssue {
    let row = &view.data.as_ref().unwrap().rows[0];
    view.listed_issue(row).unwrap().clone()
}

/// The menu's target, as a menu opened now holds it.
fn opened(view: &GitHubView) -> IssueTarget {
    view.issue_target(&listed(view)).unwrap()
}

fn labels(entries: &[IssueMenuEntry]) -> Vec<(&str, bool)> {
    entries
        .iter()
        .map(|entry| (entry.label, entry.enabled))
        .collect()
}

fn subscribe(
    cx: &mut gpui_kit::TestAppContext,
    view: &Entity<GitHubView>,
) -> Rc<RefCell<Vec<Handoff>>> {
    let handed = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let handed = handed.clone();
        cx.subscribe(view, move |_, event: &GitHubEvent, _| {
            if let GitHubEvent::StartRalph(handoff) = event {
                handed.borrow_mut().push(handoff.clone());
            }
        })
        .detach();
    });
    handed
}

/// The issue page's handoff for issue 12: the title and body read from
/// GitHub, which the user reviews in the form before Launch.
fn expected() -> Handoff {
    Handoff::issue(
        buddy_core::ralph::binding::GitHubBinding::new(42, "team/private").unwrap(),
        12,
        "Crash on save",
        BODY,
        Some(PathBuf::from("/code/team").join("private")),
        Some("First".into()),
    )
}

#[gpui_kit::test]
fn the_issue_row_menu_has_electrons_entries_in_order(cx: &mut gpui_kit::TestAppContext) {
    let view = issue_view(cx, "open");
    cx.update(|cx| {
        view.update(cx, |view, _| {
            let issue = listed(view);
            assert_eq!(
                labels(&view.issue_menu_entries(Some(&issue))),
                vec![
                    ("View Details", true),
                    ("Start Ralph Loop…", true),
                    ("Copy Link", true),
                    ("Open on GitHub", true),
                ]
            );
            // Electron's closed issue keeps its place, disabled.
            let closed = ListedIssue {
                open: false,
                ..issue.clone()
            };
            assert_eq!(
                labels(&view.issue_menu_entries(Some(&closed))),
                vec![
                    ("View Details", true),
                    ("Issue Closed", false),
                    ("Copy Link", true),
                    ("Open on GitHub", true),
                ]
            );
            // Opened while the list loads, the menu has no read to act on.
            view.loading = true;
            assert!(view.issue_target(&issue).is_none());
            assert!(
                view.issue_menu_entries(None)
                    .iter()
                    .all(|entry| !entry.enabled)
            );
            view.loading = false;
            // The PR lists and other routes offer no issue menu.
            view.route = Route::Repository(repo(), RepoTab::Pulls);
            assert!(
                view.listed_issue(&view.data.as_ref().unwrap().rows[0])
                    .is_none()
            );
        })
    });
}

#[gpui_kit::test]
fn start_ralph_loop_reads_the_issue_and_hands_its_body_to_ralph(cx: &mut gpui_kit::TestAppContext) {
    let api = Arc::new(IssueApi::default());
    let (_, view) = issue_window(cx, "open", api.clone());
    let handed = subscribe(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_issue_action(&opened(view), IssueAction::StartRalph, cx);
            // Pending: the entry says so and nothing has opened yet.
            let issue = listed(view);
            assert_eq!(
                labels(&view.issue_menu_entries(Some(&issue)))[1],
                (READING_ISSUE, false)
            );
            assert!(
                view.status
                    .as_deref()
                    .is_some_and(|status| status.starts_with("Reading"))
            );
        })
    });
    assert!(
        handed.borrow().is_empty(),
        "opened before the read finished"
    );
    cx.run_until_parked();
    let handed = handed.borrow();
    assert_eq!(*handed, vec![expected()], "the issue page's Ralph handoff");
    assert_eq!(handed[0].branch, "fix/issue-12");
    assert_eq!(
        handed[0].prompt,
        format!(
            "Fix GitHub Issue #12: Crash on save\n\n{BODY}\n\nImplement the fix, run tests, and commit your changes."
        )
    );
    // Read the issue and its repository identity once, as the list's account.
    assert_eq!(
        calls(&api),
        vec![
            (
                "First".to_owned(),
                "/repos/team/private/issues/12".to_owned()
            ),
            ("First".to_owned(), "/graphql".to_owned()),
        ]
    );
    cx.update(|cx| {
        view.update(cx, |view, _| {
            let issue = listed(view);
            assert_eq!(
                labels(&view.issue_menu_entries(Some(&issue)))[1],
                ("Start Ralph Loop…", true)
            );
            assert_eq!(view.status, None);
        })
    });
}

#[gpui_kit::test]
fn a_replaced_same_slug_issue_with_different_global_id_is_refused(
    cx: &mut gpui_kit::TestAppContext,
) {
    // Displayed row came from repo A (issue id 9012), but fresh reads at the same slug
    // return repo B's issue #12 (issue id 99999). Must refuse with ISSUE_MENU_STALE.
    let api = Arc::new(IssueApi {
        issue_id_override: Some(99999),
        ..IssueApi::default()
    });
    let (_, view) = issue_window(cx, "open", api);
    let handed = subscribe(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_issue_action(&opened(view), IssueAction::StartRalph, cx);
        })
    });
    cx.run_until_parked();
    assert!(handed.borrow().is_empty(), "replacement issue opened form");
    cx.update(|cx| {
        assert_eq!(view.read(cx).status.as_deref(), Some(ISSUE_MENU_STALE));
    });
}

#[gpui_kit::test]
fn a_failed_issue_read_opens_no_form(cx: &mut gpui_kit::TestAppContext) {
    let api = Arc::new(IssueApi {
        fail: true,
        ..IssueApi::default()
    });
    let (_, view) = issue_window(cx, "open", api.clone());
    let handed = subscribe(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_issue_action(&opened(view), IssueAction::StartRalph, cx);
        })
    });
    cx.run_until_parked();
    assert!(handed.borrow().is_empty(), "a failed read opened the form");
    assert_eq!(calls(&api).len(), 1);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            let status = view.status.clone().unwrap_or_default();
            assert!(
                status.starts_with("Could not read team/private #12"),
                "failure status"
            );
            assert!(status.ends_with("Nothing was opened."), "failure status");
            let issue = listed(view);
            assert_eq!(
                labels(&view.issue_menu_entries(Some(&issue)))[1],
                ("Start Ralph Loop…", true),
                "the entry can be chosen again"
            );
        })
    });
}

/// A read that finishes after its list was refreshed, left or shown for
/// another account, or after another click replaced it, opens nothing.
#[gpui_kit::test]
fn a_stale_issue_read_is_dropped(cx: &mut gpui_kit::TestAppContext) {
    let api = Arc::new(IssueApi::default());
    let (_, view) = issue_window(cx, "open", api.clone());
    let handed = subscribe(cx, &view);
    let start = |cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.run_issue_action(&opened(view), IssueAction::StartRalph, cx)
            })
        })
    };
    let restore = |cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                view.change_account(Some(account("First")), cx);
                view.navigate(Route::Repository(repo(), RepoTab::Issues), cx);
                shown(view, vec![data::issue_row(&repo(), summary("open"))]);
            })
        })
    };

    // Refreshed, even to the same issue, while the read ran.
    start(cx);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            let request = LoadContext {
                ticket: view.selection.begin().unwrap(),
                force: true,
                more: false,
                write_key: view.current_write_key(),
                can_unlock: true,
            };
            let rows = vec![data::issue_row(&repo(), summary("open"))];
            view.receive_load(
                request,
                Ok(PageData {
                    rows,
                    ..Default::default()
                }),
            );
        })
    });
    cx.run_until_parked();
    assert!(
        handed.borrow().is_empty(),
        "refresh: a stale read opened the form"
    );
    cx.update(|cx| {
        view.update(cx, |view, _| {
            assert_eq!(view.status.as_deref(), Some(ISSUE_MENU_STALE));
            assert!(view.issue_read.is_none());
        })
    });

    // Another account.
    start(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.change_account(Some(account("Second")), cx);
            view.navigate(Route::Repository(repo(), RepoTab::Issues), cx);
            shown(view, vec![data::issue_row(&repo(), summary("open"))]);
        })
    });
    cx.run_until_parked();
    assert!(
        handed.borrow().is_empty(),
        "account: a stale read opened the form"
    );

    // Another route.
    restore(cx);
    start(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.navigate(Route::Repository(repo(), RepoTab::ClosedIssues), cx);
        })
    });
    cx.run_until_parked();
    assert!(
        handed.borrow().is_empty(),
        "route: a stale read opened the form"
    );

    // A second click replaces the first: one form opens.
    restore(cx);
    start(cx);
    start(cx);
    cx.run_until_parked();
    assert_eq!(handed.borrow().len(), 1, "a replaced read opened a form");
}

#[gpui_kit::test]
fn a_closed_issue_starts_no_ralph_loop(cx: &mut gpui_kit::TestAppContext) {
    let view = issue_view(cx, "closed");
    let handed = subscribe(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_issue_action(&opened(view), IssueAction::StartRalph, cx);
        })
    });
    assert!(handed.borrow().is_empty(), "closed issue sent a handoff");
}

#[gpui_kit::test]
fn copy_link_and_view_details_act_on_the_rows_issue(cx: &mut gpui_kit::TestAppContext) {
    let view = issue_view(cx, "open");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.run_issue_action(&opened(view), IssueAction::CopyLink, cx);
            assert_eq!(
                view.status.as_deref(),
                Some("Link copied · team/private #12")
            );
        });
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("https://github.com/team/private/issues/12".into())
        );
        view.update(cx, |view, cx| {
            let mut recorded = Vec::new();
            view.run_issue_action_with(&opened(view), IssueAction::ViewDetails, cx, |open, _| {
                recorded.push(open)
            });
            assert_eq!(view.route, Route::Issue(repo(), 12));
            assert_eq!(recorded.len(), 1, "View Details counts one opened tab");
        });
    });
}

#[gpui_kit::test]
fn a_stale_issue_menu_sends_nothing(cx: &mut gpui_kit::TestAppContext) {
    let view = issue_view(cx, "open");
    let handed = subscribe(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            // Refreshed before the click, even to the same issue.
            let open = opened(view);
            let request = LoadContext {
                ticket: view.selection.begin().unwrap(),
                force: true,
                more: false,
                write_key: view.current_write_key(),
                can_unlock: true,
            };
            let rows = vec![data::issue_row(&repo(), summary("open"))];
            view.receive_load(
                request,
                Ok(PageData {
                    rows,
                    ..Default::default()
                }),
            );
            for action in [
                IssueAction::StartRalph,
                IssueAction::ViewDetails,
                IssueAction::CopyLink,
            ] {
                view.status = None;
                view.run_issue_action(&open, action, cx);
                assert_eq!(view.status.as_deref(), Some(ISSUE_MENU_STALE));
            }
            assert_eq!(view.route, Route::Repository(repo(), RepoTab::Issues));

            // A refresh still running at the click.
            let open = opened(view);
            view.selection.begin();
            view.loading = true;
            view.run_issue_action(&open, IssueAction::StartRalph, cx);
            view.loading = false;

            // The issue left the shown read.
            let open = opened(view);
            shown(view, Vec::new());
            view.run_issue_action(&open, IssueAction::StartRalph, cx);

            // Another account's list of the same repository.
            shown(view, vec![data::issue_row(&repo(), summary("open"))]);
            let open = opened(view);
            view.change_account(Some(account("Second")), cx);
            view.navigate(Route::Repository(repo(), RepoTab::Issues), cx);
            shown(view, vec![data::issue_row(&repo(), summary("open"))]);
            view.run_issue_action(&open, IssueAction::StartRalph, cx);

            // The closed list, for the same account.
            let open = opened(view);
            view.navigate(Route::Repository(repo(), RepoTab::ClosedIssues), cx);
            shown(view, vec![data::issue_row(&repo(), summary("open"))]);
            view.run_issue_action(&open, IssueAction::StartRalph, cx);
            assert_eq!(view.status.as_deref(), Some(ISSUE_MENU_STALE));
        })
    });
    cx.run_until_parked();
    assert!(handed.borrow().is_empty(), "a stale menu sent a handoff");
}

#[gpui_kit::test]
fn right_clicking_an_issue_row_opens_electrons_menu_and_starts_ralph(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (window, view) = issue_window(cx, "open", Arc::new(IssueApi::default()));
    let handed = subscribe(cx, &view);
    let mut visual = VisualTestContext::from_window(window, cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    let row = visual.debug_bounds("github-item-row-0").unwrap();
    let press = row.origin + gpui_kit::point(px(40.), px(10.));
    visual.simulate_mouse_down(press, MouseButton::Right, Default::default());
    visual.simulate_mouse_up(press, MouseButton::Right, Default::default());
    visual.run_until_parked();
    let item = visual.update(|window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
        window.within("popup-menu").find(1usize).bounds()
    });
    visual.simulate_mouse_move(item.center(), None, Default::default());
    visual.simulate_click(item.center(), Default::default());
    visual.run_until_parked();
    assert_eq!(
        *handed.borrow(),
        vec![expected()],
        "the menu's Ralph handoff"
    );
}
