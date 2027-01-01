//! The row menu's Address Unresolved Comments (usePRContextMenu.ts:140).
use super::super::address_fixture::{Gates, Review, thread};
use super::super::tests::{account, setup};
use super::*;
use crate::copilot_view::chat::AssistantPrompt;
use buddy_core::github::{PullSummary, RepositoryRef};
use std::{cell::RefCell, rc::Rc, sync::Arc};

/// Equality that never prints either side: these values hold account
/// names, prompts, pull request identities and review context, which test
/// output must not show. A failure names only the check.
macro_rules! same {
    ($left:expr, $right:expr $(,)?) => {
        assert!($left == $right, "values differ (not printed)")
    };
    ($left:expr, $right:expr, $($label:tt)+) => {
        assert!($left == $right, $($label)+)
    };
}

pub(super) const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

pub(super) fn target() -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), 7).unwrap()
}

pub(super) fn summary(threads: u64) -> PullSummary {
    PullSummary {
        target: target(),
        repo_full_name: Some("team/private".into()),
        repository_id: Some(101),
        title: "Listed fixture review".into(),
        author: "fixture-author".into(),
        author_avatar_url: None,
        body: None,
        state: "OPEN".into(),
        created_at: "2026-10-15T12:00:00Z".into(),
        updated_at: "2026-10-15T12:00:00Z".into(),
        merged_at: None,
        head_branch: "feature".into(),
        base_branch: "main".into(),
        head_sha: HEAD.into(),
        draft: false,
        i_approved: false,
        approval_count: Some(0),
        assignee_count: Some(0),
        labels: Vec::new(),
        review_decision: None,
        thread_count: threads,
        threads_resolved: Some(0),
        threads_unresolved: Some(threads),
        changed_files: 1,
        assignees: Vec::new(),
        requested_reviewers: Vec::new(),
        latest_reviews: Vec::new(),
        commit_count: None,
        comment_count: None,
        closing_issues: Vec::new(),
    }
}

pub(super) fn list_view(
    cx: &mut gpui_kit::TestAppContext,
    review: Arc<Review>,
    threads: u64,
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
                    view.clients = GitHubClients::with_transport(review);
                    view.change_account(Some(account("First")), cx);
                    view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
                    show(&mut view, threads);
                    // Shown in the shell, as when the row is right-clicked.
                    view.active = true;
                    view
                })
            })
        }))
        .unwrap();
    entity
}

pub(super) fn show(view: &mut GitHubView, threads: u64) {
    let scope = view.account.clone().unwrap_or_else(|| account("First"));
    view.data = Some(PageData {
        title: "Needs Review".into(),
        rows: vec![data::pull_row(scope, summary(threads))],
        ..Default::default()
    });
}

/// Another list is shown and the row listed again, the fixture not being
/// asked to load it.
pub(super) fn show_list(view: &mut GitHubView, mode: PrMode, cx: &mut Context<GitHubView>) {
    let active = view.active;
    view.active = false;
    view.navigate(Route::Pulls(mode), cx);
    view.active = active;
    show(view, 1);
}

pub(super) fn listed(view: &GitHubView) -> ListedPull {
    let row = &view.data.as_ref().unwrap().rows[0];
    view.listed(row).unwrap().clone()
}

fn entry(view: &GitHubView) -> (String, bool) {
    let entries = view.menu_entries(&listed(view));
    let entry = &entries[2];
    same!(entry.action, RowAction::AddressComments);
    (entry.label.clone(), entry.enabled)
}

pub(super) fn sent(
    cx: &mut gpui_kit::TestAppContext,
    view: &Entity<GitHubView>,
) -> Rc<RefCell<Vec<AssistantPrompt>>> {
    let sent = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let sent = sent.clone();
        cx.subscribe(view, move |_, event: &GitHubEvent, _| {
            if let GitHubEvent::SendAssistantPrompt(prompt) = event {
                sent.borrow_mut().push(prompt.clone());
            }
        })
        .detach();
    });
    sent
}

fn click(cx: &mut gpui_kit::TestAppContext, view: &Entity<GitHubView>) {
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let open = view.row_target(&listed(view)).unwrap();
            view.run_row_action(&open, RowAction::AddressComments, cx);
        })
    });
}

const STOPPED: &str = "Address Unresolved Comments stopped: the pull request list changed before its review threads were read. Choose it again.";

#[gpui_kit::test]
fn address_unresolved_comments_sends_the_frozen_payload_with_the_unresolved_threads(
    cx: &mut gpui_kit::TestAppContext,
) {
    let review = Arc::new(Review::new(vec![vec![
        thread("PRRT_done", true, &["RESOLVEDTEXT already fixed"]),
        thread("PRRT_open", false, &["Please rename UNRESOLVEDTEXT"]),
    ]]));
    let view = list_view(cx, review.clone(), 2);
    let sent = sent(cx, &view);
    cx.update(|cx| {
        // Electron reads copilot.premiumModel as the entry is clicked.
        let mut config = Settings::global(cx).config.clone();
        config.copilot.premium_model = "premium-fixture".into();
        config.copilot.model = "fallback-fixture".into();
        cx.set_global(Settings::new(config));
        view.update(cx, |view, cx| {
            same!(entry(view), ("Address Unresolved Comments".into(), true));
            let open = view.row_target(&listed(view)).unwrap();
            view.run_row_action(&open, RowAction::AddressComments, cx);
            same!(
                view.status.as_deref(),
                Some("Reading the unresolved review threads of team/private #7…")
            );
            // One read at a time.
            same!(entry(view), ("Address Unresolved Comments".into(), false));
        });
        // J1: later settings do not reach the payload.
        let mut config = Settings::global(cx).config.clone();
        config.copilot.premium_model = "changed-premium".into();
        config.copilot.model = "changed-model".into();
        cx.set_global(Settings::new(config));
    });
    cx.run_until_parked();
    let sent = sent.borrow();
    same!(sent.len(), 1);
    let prompt = &sent[0];
    same!(prompt.prompt, address_comments::prompt(&target()));
    same!(prompt.model.as_deref(), Some("premium-fixture"));
    same!(prompt.fallback_model.as_deref(), Some("fallback-fixture"));
    same!(prompt.account.as_deref(), Some("First"));
    same!(
        prompt.subject.as_deref(),
        Some("team/private #7 at abcdef0")
    );
    same!(
        prompt.context_label.as_deref(),
        Some("1 unresolved review thread (src/lib.rs)")
    );
    let context = prompt.context.as_deref().unwrap();
    assert!(
        context.contains("Please rename UNRESOLVEDTEXT"),
        "the unresolved thread"
    );
    assert!(context.contains(HEAD), "the head the list showed");
    assert!(!context.contains("RESOLVEDTEXT already"));
    // The resolved thread's comments were never requested.
    same!(
        review.reads(),
        ["threads page 0", "comments of PRRT_open page 0"]
    );
    cx.update(|cx| {
        let view = view.read(cx);
        same!(
            view.status.as_deref(),
            Some(
                "Handing to Copilot Assistant · team/private #7 · 1 unresolved review thread (src/lib.rs)…"
            )
        );
        same!(entry(view), ("Address Unresolved Comments".into(), true));
    });
}

#[gpui_kit::test]
fn a_pr_without_threads_offers_none_and_resolved_threads_send_nothing(
    cx: &mut gpui_kit::TestAppContext,
) {
    let review = Arc::new(Review::new(vec![vec![thread(
        "PRRT_done",
        true,
        &["Done"],
    )]]));
    let view = list_view(cx, review.clone(), 0);
    let sent = sent(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            same!(entry(view), ("No Unresolved Comments".into(), false));
            // A disabled entry does nothing even when reached directly.
            let open = view.row_target(&listed(view)).unwrap();
            view.run_row_action(&open, RowAction::AddressComments, cx);
            assert!(view.status.is_none());
            show(view, 1);
            view.run_row_action(&open, RowAction::AddressComments, cx);
        })
    });
    cx.run_until_parked();
    assert!(sent.borrow().is_empty());
    same!(review.reads(), ["threads page 0"]);
    cx.update(|cx| {
        same!(
            view.read(cx).status.as_deref(),
            Some("team/private #7 has no unresolved review comments.")
        );
    });
}

/// J5: nothing is sent when no unresolved thread fits the budget.
#[gpui_kit::test]
fn a_thread_too_large_for_the_budget_sends_nothing(cx: &mut gpui_kit::TestAppContext) {
    let huge = "x".repeat(97 * 1024);
    let review = Arc::new(Review::new(vec![vec![thread(
        "PRRT_open",
        false,
        &[&huge],
    )]]));
    let view = list_view(cx, review, 1);
    let sent = sent(cx, &view);
    click(cx, &view);
    cx.run_until_parked();
    assert!(sent.borrow().is_empty());
    cx.update(|cx| {
        same!(
            view.read(cx).status.as_deref(),
            Some(
                "Nothing was sent: none of team/private #7's 1 unresolved review threads fits the assistant's context budget. Open them on GitHub."
            )
        );
    });
}

/// J4: every change below ends the click; its read completes to nothing.
#[gpui_kit::test]
fn a_read_completing_after_its_click_was_invalidated_does_nothing(
    cx: &mut gpui_kit::TestAppContext,
) {
    let review = Arc::new(Review::new(vec![vec![thread(
        "PRRT_open",
        false,
        &["Please rename"],
    )]]));
    let view = list_view(cx, review.clone(), 1);
    let sent = sent(cx, &view);
    type Change = fn(&mut GitHubView, &mut Context<GitHubView>);
    let changes: [(&str, Change); 5] = [
        ("left the view", |view, cx| {
            view.set_active(false, cx);
            view.active = true;
        }),
        ("another list, then back to it", |view, cx| {
            show_list(view, PrMode::MyPrs, cx);
            show_list(view, PrMode::NeedsReview, cx);
        }),
        ("the list was read again", |view, _| {
            let request = LoadContext {
                ticket: view.selection.begin().unwrap(),
                force: true,
                more: false,
                write_key: None,
                can_unlock: false,
            };
            view.receive_load(request, Ok(PageData::default()));
            show(view, 1);
        }),
        ("another account, then back to it", |view, cx| {
            view.active = false;
            view.change_account(Some(account("Second")), cx);
            view.change_account(Some(account("First")), cx);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            view.active = true;
            show(view, 1);
        }),
        ("the cache was cleared", |view, cx| {
            view.active = false;
            view.clear_cache(cx);
            view.active = true;
            show(view, 1);
        }),
    ];
    for (name, change) in changes {
        let status = cx.update(|cx| {
            view.update(cx, |view, cx| {
                let open = view.row_target(&listed(view)).unwrap();
                view.run_row_action(&open, RowAction::AddressComments, cx);
                assert!(view.addressing.is_some(), "{name}");
                change(view, cx);
                assert!(view.addressing.is_none(), "{name}");
                if name == "left the view" {
                    same!(view.status.as_deref(), Some(STOPPED));
                }
                view.status.clone()
            })
        });
        cx.run_until_parked();
        assert!(sent.borrow().is_empty(), "{name}: never sent");
        cx.update(|cx| {
            let view = view.read(cx);
            // The stale reply changed nothing, not even the status.
            same!(view.status, status, "{name}");
            same!(entry(view), ("Address Unresolved Comments".into(), true));
        });
    }
    same!(
        review.reads().len(),
        0,
        "a click ended before its read began makes no request"
    );
    // A click left alone sends.
    click(cx, &view);
    cx.run_until_parked();
    same!(sent.borrow().len(), 1);
}

#[gpui_kit::test]
fn another_accounts_list_refuses_the_open_menu(cx: &mut gpui_kit::TestAppContext) {
    let review = Arc::new(Review::new(vec![vec![thread(
        "PRRT_open",
        false,
        &["Please rename"],
    )]]));
    let view = list_view(cx, review.clone(), 1);
    let sent = sent(cx, &view);
    let open = cx.update(|cx| {
        let view = view.read(cx);
        view.row_target(&listed(view)).unwrap()
    });
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.active = false;
            view.change_account(Some(account("Second")), cx);
            view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
            view.active = true;
            show(view, 1);
            view.run_row_action(&open, RowAction::AddressComments, cx);
            same!(
                view.status.as_deref(),
                Some("This pull request is no longer in the shown list.")
            );
            assert!(view.addressing.is_none());
        })
    });
    cx.run_until_parked();
    assert!(sent.borrow().is_empty());
    assert!(review.reads().is_empty());
}

#[gpui_kit::test]
fn a_failed_thread_read_is_shown_and_sends_nothing(cx: &mut gpui_kit::TestAppContext) {
    let mut review = Review::new(vec![vec![thread("PRRT_open", false, &["x"])]]);
    review.fail = Some(1);
    let view = list_view(cx, Arc::new(review), 1);
    let sent = sent(cx, &view);
    click(cx, &view);
    cx.run_until_parked();
    assert!(sent.borrow().is_empty());
    cx.update(|cx| {
        let view = view.read(cx);
        same!(
            view.status.as_deref(),
            Some(GitHubError::Network.to_string().as_str())
        );
        same!(entry(view), ("Address Unresolved Comments".into(), true));
    });
}

/// J4: Refresh starts a list read, which ends the click at once; a list
/// read that fails ends it too.
#[gpui_kit::test]
fn refresh_or_a_failed_list_read_during_a_thread_read_ends_the_click(
    cx: &mut gpui_kit::TestAppContext,
) {
    let gates = Arc::new(Gates::default());
    let mut review = Review::new(vec![vec![thread("PRRT_open", false, &["Please rename"])]]);
    review.gates = Some(gates.clone());
    let review = Arc::new(review);
    let view = list_view(cx, review.clone(), 1);
    let sent = sent(cx, &view);
    // Refresh as the click starts: the read stops before its first request.
    click(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.load(true, false, cx);
            assert!(view.addressing.is_none(), "Refresh ended the click");
        })
    });
    cx.run_until_parked();
    while gates.release() {
        cx.run_until_parked();
    }
    assert!(sent.borrow().is_empty());
    assert!(review.reads().is_empty(), "no thread read was made");
    // A list read under way when the click starts, which then fails.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            show(view, 1);
            view.load(true, false, cx);
        })
    });
    cx.run_until_parked();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            show(view, 1);
            let open = view.row_target(&listed(view)).unwrap();
            view.run_row_action(&open, RowAction::AddressComments, cx);
            assert!(view.addressing.is_some());
        })
    });
    cx.run_until_parked();
    // The multi-account list read was asked for first across both configured
    // accounts, so releasing both accounts' list gates fails the list read first.
    assert!(gates.release());
    assert!(gates.release());
    cx.run_until_parked();
    cx.update(|cx| {
        assert!(
            view.read(cx).addressing.is_none(),
            "the failed read ended it"
        )
    });
    while gates.release() {
        cx.run_until_parked();
    }
    assert!(sent.borrow().is_empty());
    // The click's read stopped before asking for comments.
    assert!(
        review
            .reads()
            .iter()
            .all(|read| !read.starts_with("comments")),
        "a comment was read after the click ended"
    );
}

/// J4: an invalidated click stops issuing requests.
#[gpui_kit::test]
fn an_invalidated_click_makes_no_further_requests(cx: &mut gpui_kit::TestAppContext) {
    let gates = Arc::new(Gates::default());
    let mut review = Review::new(vec![vec![thread("PRRT_open", false, &["Please rename"])]]);
    review.gates = Some(gates.clone());
    let review = Arc::new(review);
    let view = list_view(cx, review.clone(), 1);
    let sent = sent(cx, &view);
    click(cx, &view);
    cx.run_until_parked();
    same!(gates.waiting(), 1, "the thread states are asked for");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.set_active(false, cx);
            view.active = true;
        })
    });
    assert!(gates.release());
    cx.run_until_parked();
    same!(gates.waiting(), 0, "no comment request follows");
    same!(review.reads(), ["threads page 0"]);
    assert!(sent.borrow().is_empty());
}

#[gpui_kit::test]
fn a_head_that_moved_since_the_list_was_read_sends_nothing(cx: &mut gpui_kit::TestAppContext) {
    let mut review = Review::new(vec![vec![thread("PRRT_open", false, &["Please rename"])]]);
    review.head = "1111111111111111111111111111111111111111";
    let review = Arc::new(review);
    let view = list_view(cx, review.clone(), 1);
    let sent = sent(cx, &view);
    click(cx, &view);
    cx.run_until_parked();
    assert!(sent.borrow().is_empty());
    same!(review.reads(), ["threads page 0"]);
    cx.update(|cx| {
        same!(
            view.read(cx).status.as_deref(),
            Some(
                "Nothing was sent: team/private #7 changed since the list was read (its head is now 1111111). Refresh the list and choose Address Unresolved Comments again."
            )
        );
    });
}

/// The list says what the assistant did with the payload it handed over:
/// started, queued or refused. A reply for an earlier hand-off is ignored.
#[gpui_kit::test]
fn the_list_shows_what_the_assistant_did_with_the_payload(cx: &mut gpui_kit::TestAppContext) {
    use crate::copilot_view::chat::InjectOutcome;
    let review = Arc::new(Review::new(vec![vec![thread(
        "PRRT_open",
        false,
        &["Please rename"],
    )]]));
    let view = list_view(cx, review, 1);
    let sent = sent(cx, &view);
    let cases = [
        (
            Some(InjectOutcome::Started),
            "Sent to Copilot Assistant · team/private #7 · 1 unresolved review thread (src/lib.rs)",
        ),
        (
            Some(InjectOutcome::Queued),
            "Queued in Copilot Assistant · team/private #7 · 1 unresolved review thread (src/lib.rs)",
        ),
        (
            Some(InjectOutcome::Refused),
            "Not sent: Copilot Assistant already holds a queued prompt. Send or discard it, then choose Address Unresolved Comments for team/private #7 again.",
        ),
        (
            Some(InjectOutcome::Dropped),
            "Not sent: the pull request list changed before the prompt for team/private #7 could be sent.",
        ),
        (
            None,
            "Not sent: the assistant closed before the prompt for team/private #7 reached it.",
        ),
    ];
    for (outcome, status) in cases {
        click(cx, &view);
        cx.run_until_parked();
        let subject = sent.borrow().last().unwrap().subject.clone();
        cx.update(|cx| {
            view.update(cx, |view, cx| {
                // Another hand-off's reply changes nothing.
                let before = view.status.clone();
                view.assistant_took(Some("other/repo #1 at 0000000"), outcome, cx);
                same!(view.status, before, "another hand-off's reply");
                view.assistant_took(subject.as_deref(), outcome, cx);
                same!(
                    view.status.as_deref(),
                    Some(status),
                    "the assistant's outcome"
                );
                // Only the first reply counts.
                view.assistant_took(subject.as_deref(), Some(InjectOutcome::Started), cx);
                same!(view.status.as_deref(), Some(status), "a second reply");
            })
        });
    }
}
