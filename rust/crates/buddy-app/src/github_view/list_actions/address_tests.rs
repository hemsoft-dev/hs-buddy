//! The row menu's Address Unresolved Comments (usePRContextMenu.ts:140).
use super::super::address_fixture::{Gates, Review, thread};
use super::super::tests::{account, setup};
use super::*;
use crate::copilot_view::chat::AssistantPrompt;
use buddy_core::github::{PullSummary, RepositoryRef};
use std::{cell::RefCell, rc::Rc, sync::Arc};

pub(super) const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

pub(super) fn target() -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), 7).unwrap()
}

pub(super) fn summary(threads: u64) -> PullSummary {
    PullSummary {
        target: target(),
        title: "Listed fixture review".into(),
        author: "fixture-author".into(),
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
        review_decision: None,
        thread_count: threads,
        changed_files: 1,
    }
}

pub(super) fn list_view(
    cx: &mut gpui_kit::TestAppContext,
    review: Arc<Review>,
    threads: u64,
) -> Entity<GitHubView> {
    let mut entity = None;
    cx.update(|cx| {
        setup(cx);
        cx.set_global(Runtime::for_test(cx.background_executor().clone()));
        gpui_kit::open_window(Default::default(), cx, |window, cx| {
            let view = cx.new(|cx| {
                let mut view = GitHubView::new(window, cx);
                view.clients = GitHubClients::with_transport(review);
                view.change_account(Some(account("First")), cx);
                view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
                show(&mut view, threads);
                // Shown in the shell, as when the row is right-clicked.
                view.active = true;
                view
            });
            entity = Some(view.clone());
            view
        })
        .unwrap();
    });
    entity.unwrap()
}

pub(super) fn show(view: &mut GitHubView, threads: u64) {
    view.data = Some(PageData {
        title: "Needs Review".into(),
        rows: vec![data::pull_row(summary(threads))],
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
    assert_eq!(entry.action, RowAction::AddressComments);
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
            assert_eq!(entry(view), ("Address Unresolved Comments".into(), true));
            let open = view.row_target(&listed(view)).unwrap();
            view.run_row_action(&open, RowAction::AddressComments, cx);
            assert_eq!(
                view.status.as_deref(),
                Some("Reading the unresolved review threads of team/private #7…")
            );
            // One read at a time.
            assert_eq!(entry(view), ("Address Unresolved Comments".into(), false));
        });
        // J1: later settings do not reach the payload.
        let mut config = Settings::global(cx).config.clone();
        config.copilot.premium_model = "changed-premium".into();
        config.copilot.model = "changed-model".into();
        cx.set_global(Settings::new(config));
    });
    cx.run_until_parked();
    let sent = sent.borrow();
    assert_eq!(sent.len(), 1);
    let prompt = &sent[0];
    assert_eq!(prompt.prompt, address_comments::prompt(&target()));
    assert_eq!(prompt.model.as_deref(), Some("premium-fixture"));
    assert_eq!(prompt.fallback_model.as_deref(), Some("fallback-fixture"));
    assert_eq!(prompt.account.as_deref(), Some("First"));
    assert_eq!(
        prompt.subject.as_deref(),
        Some("team/private #7 at abcdef0")
    );
    assert_eq!(
        prompt.context_label.as_deref(),
        Some("1 unresolved review thread (src/lib.rs)")
    );
    let context = prompt.context.as_deref().unwrap();
    assert!(
        context.contains("Please rename UNRESOLVEDTEXT"),
        "{context}"
    );
    assert!(context.contains(HEAD), "the head the list showed");
    assert!(!context.contains("RESOLVEDTEXT already"));
    // The resolved thread's comments were never requested.
    assert_eq!(
        review.reads(),
        ["threads page 0", "comments of PRRT_open page 0"]
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(
            view.status.as_deref(),
            Some(
                "Sent to Copilot Assistant · team/private #7 · 1 unresolved review thread (src/lib.rs)"
            )
        );
        assert_eq!(entry(view), ("Address Unresolved Comments".into(), true));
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
            assert_eq!(entry(view), ("No Unresolved Comments".into(), false));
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
    assert_eq!(review.reads(), ["threads page 0"]);
    cx.update(|cx| {
        assert_eq!(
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
        assert_eq!(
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
                    assert_eq!(view.status.as_deref(), Some(STOPPED));
                }
                view.status.clone()
            })
        });
        cx.run_until_parked();
        assert!(sent.borrow().is_empty(), "{name}: never sent");
        cx.update(|cx| {
            let view = view.read(cx);
            // The stale reply changed nothing, not even the status.
            assert_eq!(view.status, status, "{name}");
            assert_eq!(entry(view), ("Address Unresolved Comments".into(), true));
        });
    }
    assert_eq!(review.reads().len(), 10, "each stale click read once");
    // A click left alone sends.
    click(cx, &view);
    cx.run_until_parked();
    assert_eq!(sent.borrow().len(), 1);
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
            assert_eq!(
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
        assert_eq!(
            view.status.as_deref(),
            Some(GitHubError::Network.to_string().as_str())
        );
        assert_eq!(entry(view), ("Address Unresolved Comments".into(), true));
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
    // Refresh while the read waits.
    click(cx, &view);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.load(true, false, cx);
            assert!(view.addressing.is_none(), "Refresh ended the click");
        })
    });
    while gates.release() {
        cx.run_until_parked();
    }
    assert!(sent.borrow().is_empty());
    // A list read under way when the click starts, which then fails.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            show(view, 1);
            view.load(true, false, cx);
            show(view, 1);
            let open = view.row_target(&listed(view)).unwrap();
            view.run_row_action(&open, RowAction::AddressComments, cx);
            assert!(view.addressing.is_some());
        })
    });
    // The list read was asked for first, so it fails first.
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
        "{:?}",
        review.reads()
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
    assert_eq!(gates.waiting(), 1, "the thread states are asked for");
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.set_active(false, cx);
            view.active = true;
        })
    });
    assert!(gates.release());
    cx.run_until_parked();
    assert_eq!(gates.waiting(), 0, "no comment request follows");
    assert_eq!(review.reads(), ["threads page 0"]);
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
    assert_eq!(review.reads(), ["threads page 0"]);
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).status.as_deref(),
            Some(
                "Nothing was sent: team/private #7 changed since the list was read (its head is now 1111111). Refresh the list and choose Address Unresolved Comments again."
            )
        );
    });
}
