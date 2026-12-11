//! Electron's PR review prompt: the saved template with `{{prUrl}}`, Reset,
//! Use as default, and the review counter on the run it sends.
use super::*;
use buddy_core::copilot_backend::ReviewSnapshot;
use buddy_core::copilot_results::summaries::ThreadStats;
use buddy_core::copilot_review::{
    CapturedReview, PR_URL_TOKEN, built_in_prompt, default_prompt, resolve_template,
    template_from_prompt,
};
use buddy_core::copilot_runs::{Failure, ReviewContext};
use gpui_kit::test::TestWindowExt as _;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const URL: &str = "https://github.com/owner/repo/pull/7";

fn captured() -> CapturedReview {
    CapturedReview {
        snapshot: ReviewSnapshot {
            account: "synthetic-account".into(),
            context: ReviewContext {
                repository: "owner/repo".into(),
                pull_request: 7,
                head: "a".repeat(40),
            },
            title: "Synthetic pull request".into(),
            threads: ThreadStats {
                total: 0,
                unresolved: 0,
                outdated: 0,
            },
        },
        prompt: "Synthetic captured review".into(),
    }
}

fn open(
    cx: &mut gpui_kit::TestAppContext,
    config: buddy_core::config::AppConfig,
) -> (gpui_kit::AnyWindowHandle, Entity<ChatView>) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            cx.set_global(Runtime::for_test(cx.background_executor().clone()));
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| ChatView::new(window, cx))
            })
        }))
        .unwrap()
}

/// A captured review arrives as `prepare_review` delivers it, then a frame.
fn capture(
    cx: &mut gpui_kit::TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    view: &Entity<ChatView>,
) {
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.review = Some(captured());
            view.apply_review = true;
            cx.notify();
        })
    });
    frame(cx, handle);
}

fn frame(cx: &mut gpui_kit::TestAppContext, handle: gpui_kit::AnyWindowHandle) {
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
}

fn type_prompt(
    cx: &mut gpui_kit::TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    view: &Entity<ChatView>,
    text: &str,
) {
    let prompt = cx.update(|cx| view.read(cx).prompt.clone());
    cx.update_window(handle, |_, window, cx| {
        prompt.update(cx, |prompt, cx| prompt.set_value(text, window, cx))
    })
    .unwrap();
    frame(cx, handle);
}

fn prompt(cx: &mut gpui_kit::TestAppContext, view: &Entity<ChatView>) -> String {
    cx.update(|cx| view.read(cx).prompt.read(cx).value().to_string())
}

#[test]
fn the_url_token_is_filled_everywhere_and_a_template_without_it_is_kept() {
    assert_eq!(captured().pull_url(), URL);
    assert_eq!(
        resolve_template("Review {{prUrl}}, then {{prUrl}} again.", URL),
        format!("Review {URL}, then {URL} again.")
    );
    assert_eq!(
        resolve_template("Review the change.", URL),
        "Review the change."
    );
    assert!(built_in_prompt(URL).starts_with(&format!("Please do a thorough PR review on {URL}.")));
    // Electron trims the saved template and falls back when it is blank.
    assert_eq!(default_prompt("", URL), built_in_prompt(URL));
    assert_eq!(default_prompt(" \n\t", URL), built_in_prompt(URL));
    assert_eq!(
        default_prompt("  Look at {{prUrl}}\n", URL),
        format!("Look at {URL}")
    );
    // Use as default writes the URL back as the token, trimmed.
    assert_eq!(
        template_from_prompt(&format!("  Look at {URL} and {URL}. "), URL).as_deref(),
        Some("Look at {{prUrl}} and {{prUrl}}.")
    );
    assert_eq!(
        template_from_prompt("No link here", URL).as_deref(),
        Some("No link here")
    );
    assert_eq!(template_from_prompt(" \n ", URL), None);
    assert_eq!(PR_URL_TOKEN, "{{prUrl}}");
    // Only the complete URL is the token: a link to PR 70 or 7a stays fixed,
    // and a path after it keeps the token in front.
    assert_eq!(
        template_from_prompt(
            &format!("Compare {URL}0, {URL}a and {URL}/files with {URL}."),
            URL
        )
        .as_deref(),
        Some(
            "Compare https://github.com/owner/repo/pull/70, https://github.com/owner/repo/pull/7a and {{prUrl}}/files with {{prUrl}}."
        )
    );
}

#[gpui_kit::test]
fn a_captured_review_starts_from_the_built_in_prompt_and_reset_restores_it(
    cx: &mut gpui_kit::TestAppContext,
) {
    let (handle, view) = open(cx, buddy_core::config::AppConfig::default());
    // A draft is never replaced (D1, chat.rs); an empty prompt opens on the
    // built-in review prompt.
    capture(cx, handle, &view);
    assert_eq!(prompt(cx, &view), built_in_prompt(URL));
    type_prompt(cx, handle, &view, "An edited prompt");
    cx.update_window(handle, |_, window, cx| {
        window.click("copilot-review-prompt-reset", cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(prompt(cx, &view), built_in_prompt(URL));
}

/// A new conversation discards the capture and may run as another account,
/// so the prompt filled with the captured PR's URL is cleared with it.
#[gpui_kit::test]
fn a_new_conversation_clears_a_discarded_review_prompt(cx: &mut gpui_kit::TestAppContext) {
    let (handle, view) = open(cx, buddy_core::config::AppConfig::default());
    capture(cx, handle, &view);
    assert!(prompt(cx, &view).contains(URL));
    cx.update(|cx| view.update(cx, |view, cx| view.new_conversation(cx)));
    frame(cx, handle);
    assert_eq!(prompt(cx, &view), "");
    // Without a capture, a new conversation keeps the user's draft.
    type_prompt(cx, handle, &view, "A draft");
    cx.update(|cx| view.update(cx, |view, cx| view.new_conversation(cx)));
    frame(cx, handle);
    assert_eq!(prompt(cx, &view), "A draft");
}

#[gpui_kit::test]
fn a_template_saved_by_electron_is_used_with_the_pr_url(cx: &mut gpui_kit::TestAppContext) {
    let config = buddy_core::config::AppConfig::from_json(
        r#"{"copilot":{"prReviewPromptTemplate":"  Electron default for {{prUrl}}; cite {{prUrl}}.\n"}}"#,
    )
    .unwrap();
    let (handle, view) = open(cx, config);
    capture(cx, handle, &view);
    assert_eq!(
        prompt(cx, &view),
        format!("Electron default for {URL}; cite {URL}.")
    );
}

#[gpui_kit::test]
fn use_as_default_saves_the_template_and_reset_then_restores_it(cx: &mut gpui_kit::TestAppContext) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(
        &path,
        r#"{"copilot":{"model":"m","prReviewPromptTemplate":"","future":5},"future":6}"#,
    )
    .unwrap();
    let config = buddy_core::config::AppConfig::load_from(&path).unwrap();
    let (handle, view) = open(cx, config);
    capture(cx, handle, &view);
    // An empty prompt saves nothing.
    type_prompt(cx, handle, &view, "  ");
    cx.update(|cx| view.update(cx, |view, cx| view.save_review_prompt_at(Some(&path), cx)));
    let unchanged: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(unchanged["copilot"]["prReviewPromptTemplate"], "");

    type_prompt(cx, handle, &view, &format!(" Check {URL} twice: {URL} "));
    cx.update(|cx| view.update(cx, |view, cx| view.save_review_prompt_at(Some(&path), cx)));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        saved["copilot"]["prReviewPromptTemplate"],
        "Check {{prUrl}} twice: {{prUrl}}"
    );
    assert_eq!(saved["copilot"]["future"], 5);
    assert_eq!(saved["future"], 6);
    cx.update(|cx| {
        assert_eq!(
            Settings::global(cx)
                .config
                .copilot
                .pr_review_prompt_template,
            "Check {{prUrl}} twice: {{prUrl}}"
        );
        let view = view.read(cx);
        assert!(view.error.is_none());
        assert!(view.notice.is_some());
    });
    type_prompt(cx, handle, &view, "Another edit");
    cx.update_window(handle, |_, window, cx| {
        window.click("copilot-review-prompt-reset", cx)
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(prompt(cx, &view), format!("Check {URL} twice: {URL}"));
    // An unreadable file refuses the save and keeps the saved template.
    std::fs::write(&path, "{").unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.save_review_prompt_at(Some(&path), cx)));
    cx.update(|cx| {
        // The earlier success is not shown beside the failure.
        assert!(view.read(cx).error.is_some());
        assert!(view.read(cx).notice.is_none());
        assert_eq!(
            Settings::global(cx)
                .config
                .copilot
                .pr_review_prompt_template,
            "Check {{prUrl}} twice: {{prUrl}}"
        );
    });
}

/// A real handle whose driver never runs, so the run stays busy.
fn idle_run(temp: &tempfile::TempDir) -> Result<(RunHandle, std::future::Ready<()>), Failure> {
    copilot_assistant::start(RunOptions {
        context: RunContext {
            account: "synthetic-account".into(),
            model: "gpt-4.1".into(),
            review: None,
        },
        prompt: "Synthetic test".into(),
        saved: false,
        review: None,
        backend: None,
        executable: temp.path().join("never-start.exe"),
        owned_directory: temp.path().join("must-remain-absent"),
    })
    .map(|(run, _driver)| (run, std::future::ready(())))
}

#[gpui_kit::test]
fn the_review_runs_with_the_prompt_and_counts_once_only_when_it_starts(
    cx: &mut gpui_kit::TestAppContext,
) {
    let config = buddy_core::config::AppConfig::from_json(
        r#"{"copilot":{"prReviewPromptTemplate":"Saved review of {{prUrl}}"}}"#,
    )
    .unwrap();
    let (handle, view) = open(cx, config);
    capture(cx, handle, &view);
    let temp = tempfile::tempdir().unwrap();
    let counted = Rc::new(Cell::new(0));
    let sent = Rc::new(RefCell::new(Vec::new()));
    let run = |cx: &mut gpui_kit::TestAppContext, fail: bool| {
        let (counted, sent, temp) = (counted.clone(), sent.clone(), &temp);
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.send_with(
                    true,
                    window,
                    cx,
                    |options, _| {
                        sent.borrow_mut().push(options.prompt.clone());
                        if fail {
                            Err(Failure::InvalidContext)
                        } else {
                            idle_run(temp)
                        }
                    },
                    move |_| counted.set(counted.get() + 1),
                )
            })
        })
        .unwrap();
        cx.run_until_parked();
    };
    run(cx, true);
    assert_eq!(counted.get(), 0);
    // A failed start keeps the prompt and its actions for another try.
    assert_eq!(prompt(cx, &view), format!("Saved review of {URL}"));
    run(cx, false);
    assert_eq!(counted.get(), 1);
    run(cx, false);
    assert_eq!(counted.get(), 1);
    let sent = sent.borrow();
    assert_eq!(sent.len(), 2);
    assert!(sent[1].starts_with("Synthetic captured review"));
    assert!(sent[1].ends_with(&format!("\nUser: Saved review of {URL}")));
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.run.is_some());
        assert!(view.prompt.read(cx).value().is_empty());
    });
}
