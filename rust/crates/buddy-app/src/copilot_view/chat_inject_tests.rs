use super::super::*;
use super::{AssistantPrompt, Loader, Starter};
use buddy_core::copilot_models::Model;
use buddy_core::copilot_runs::Failure;
use futures::future::BoxFuture;
use std::cell::RefCell;
use std::rc::Rc;

const PROMPT: &str = "Address the unresolved review comments on PR #7 in team/private.";
const CONTEXT: &str = "THREADCONTEXT src/lib.rs: please rename";
/// The list's account, which read the threads.
const LIST: &str = "list-account";
/// The sidebar's own account, from Settings.
const SIDEBAR: &str = "sidebar-account";

fn configured(username: &str) -> buddy_core::config::GitHubAccount {
    buddy_core::config::GitHubAccount {
        username: username.into(),
        org: "team".into(),
        repo_root: None,
        usage_provider: None,
        extra: Default::default(),
    }
}

fn setup(cx: &mut gpui_kit::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        let mut config = buddy_core::config::AppConfig::default();
        config.copilot.gh_account = SIDEBAR.into();
        config.copilot.model = "gpt-4.1".into();
        config.github.accounts = vec![configured(LIST), configured(SIDEBAR)];
        crate::theme::install(&config, cx);
        cx.set_global(Settings::new(config));
        cx.set_global(Runtime::for_test(cx.background_executor().clone()));
    });
}

/// A chat, never drawn, as a closed assistant is; `sidebar` is the assistant.
fn chat(
    cx: &mut gpui_kit::TestAppContext,
    sidebar: bool,
) -> (gpui_kit::AnyWindowHandle, Entity<ChatView>) {
    cx.update(|cx| {
        gpui_kit::open_window(Default::default(), cx, |window, cx| {
            cx.new(|cx| {
                let mut view = ChatView::new(window, cx);
                // The section chat's badge reads a configured account's
                // quota through gh; these tests make no network reads.
                view.badge.fetch = Rc::new(|_: buddy_core::config::GitHubAccount| {
                    Box::pin(futures::future::ready(
                        Err("No quota in tests.".to_string()),
                    ))
                        as BoxFuture<
                            'static,
                            Result<buddy_core::copilot_usage::PremiumQuota, String>,
                        >
                });
                if sidebar {
                    view.set_sidebar_context(
                        crate::assistant_context::AssistantContext::section(None),
                        cx,
                    );
                }
                view
            })
        })
        .unwrap()
    })
}

fn injected(model: Option<&str>, account: Option<&str>) -> AssistantPrompt {
    AssistantPrompt {
        prompt: PROMPT.into(),
        model: model.map(Into::into),
        account: account.map(Into::into),
        context: Some(CONTEXT.into()),
        context_label: Some("1 unresolved review thread".into()),
    }
}

/// Every turn started, recorded; each stays busy and starts nothing.
struct Turns {
    seen: Rc<RefCell<Vec<RunOptions>>>,
    _temp: Rc<tempfile::TempDir>,
}

fn record_turns(cx: &mut gpui_kit::TestAppContext, view: &Entity<ChatView>, fail: bool) -> Turns {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let temp = Rc::new(tempfile::tempdir().unwrap());
    let (record, dir) = (seen.clone(), temp.clone());
    let starter: Starter = Rc::new(move |options: RunOptions, _: &RecordOptions| {
        let started = if fail {
            Err(Failure::InvalidContext)
        } else {
            copilot_assistant::start(RunOptions {
                context: options.context.clone(),
                prompt: options.prompt.clone(),
                saved: false,
                review: None,
                backend: None,
                executable: dir.path().join("never-start.exe"),
                owned_directory: dir.path().join("must-remain-absent"),
            })
            .map(|(run, _driver)| (run, Box::pin(async {}) as BoxFuture<'static, ()>))
        };
        record.borrow_mut().push(options);
        started
    });
    cx.update(|cx| view.update(cx, |view, _| view.starter = starter));
    Turns { seen, _temp: temp }
}

/// The catalogue each read returns, and the accounts read.
fn catalogue(
    cx: &mut gpui_kit::TestAppContext,
    view: &Entity<ChatView>,
    models: Option<&[&str]>,
) -> Rc<RefCell<Vec<String>>> {
    let reads = Rc::new(RefCell::new(Vec::new()));
    let record = reads.clone();
    let models: Option<Vec<Model>> = models.map(|ids| {
        ids.iter()
            .map(|id| Model {
                id: id.to_string(),
                name: id.to_string(),
            })
            .collect()
    });
    let loader: Loader = Rc::new(move |account| {
        record.borrow_mut().push(account);
        let models = models.clone().ok_or("Model discovery failed.");
        Box::pin(async move { models }) as BoxFuture<'static, Result<Vec<Model>, &'static str>>
    });
    cx.update(|cx| view.update(cx, |view, _| view.catalogue = loader));
    reads
}

fn inject(
    cx: &mut gpui_kit::TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    view: &Entity<ChatView>,
    prompt: AssistantPrompt,
) {
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.inject(prompt, window, cx))
    })
    .unwrap();
    cx.run_until_parked();
}

#[gpui_kit::test]
fn an_injected_prompt_runs_as_the_account_that_read_its_data_with_its_model_and_context(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    let reads = catalogue(cx, &view, Some(&["claude-opus-4.6", "gpt-4.1"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    let seen = turns.seen.borrow();
    assert_eq!(seen.len(), 1, "one turn starts at once, as in Electron");
    let options = &seen[0];
    assert!(!options.saved, "Electron's assistant turn is not saved");
    // Not the sidebar's Settings account: the one that read the threads.
    assert_eq!(options.context.account, LIST);
    assert_eq!(options.context.model, "claude-opus-4.6");
    assert_eq!(
        *reads.borrow(),
        [LIST],
        "the model is checked for that account"
    );
    assert!(
        options
            .prompt
            .ends_with(&format!("User: {PROMPT}\n\n{CONTEXT}")),
        "{}",
        options.prompt
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.run.is_some() && view.injected.is_none());
        let message = &view.messages[0];
        assert_eq!(message.text, PROMPT, "the context is not shown");
        assert_eq!(
            message.note.as_deref(),
            Some(
                "Model: claude-opus-4.6 · as list-account · with 1 unresolved review thread as context"
            )
        );
        // The model applies to this turn only, as Electron's per-message model.
        assert_eq!(view.model.read(cx).value(), "gpt-4.1");
        assert_eq!(view.prompt.read(cx).value(), "");
        assert!(
            view.conversation_prompt("And the next one?")
                .contains("THREADCONTEXT")
        );
    });
}

#[gpui_kit::test]
fn a_conversation_under_another_account_never_sends_the_prompt(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    // A conversation is under way as the sidebar's account.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.apply_defaults(window, cx);
            view.messages.push(Message {
                user: true,
                partial: false,
                unconfirmed: false,
                text: "Earlier question".into(),
                context: None,
                note: None,
            });
        })
    })
    .unwrap();
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    // The queued block's Send button tries again; still refused.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.send_queued(window, cx))
    })
    .unwrap();
    assert!(
        turns.seen.borrow().is_empty(),
        "never sent as sidebar-account"
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(view.account.read(cx).value(), SIDEBAR);
        assert_eq!(
            view.error.as_deref(),
            Some(
                "This prompt carries data read as list-account, but this conversation runs as sidebar-account, so it was not sent. Clear the conversation and send the request again to run it as list-account."
            )
        );
        assert_eq!(
            view.queued_state(),
            Some((PROMPT.into(), Some("claude-opus-4.6".into())))
        );
    });
    // An account that is not configured cannot run the turn either.
    cx.update(|cx| view.update(cx, |view, cx| view.new_conversation(cx)));
    inject(cx, handle, &view, injected(None, Some("unknown-account")));
    assert!(turns.seen.borrow().is_empty());
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).error.as_deref(),
            Some(
                "unknown-account is not a configured GitHub account, so this prompt was not sent."
            )
        );
    });
}

#[gpui_kit::test]
fn the_sidebar_checks_the_model_against_the_catalogue_another_chat_loaded(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    // The Copilot section's chat loads the list account's catalogue.
    let (section_handle, section) = chat(cx, false);
    catalogue(cx, &section, Some(&["gpt-4.1"]));
    cx.update_window(section_handle, |_, window, cx| {
        section.update(cx, |view, cx| {
            view.account
                .update(cx, |state, cx| state.set_value(LIST, window, cx));
            view.load_models(cx);
        })
    })
    .unwrap();
    cx.run_until_parked();
    let (handle, sidebar) = chat(cx, true);
    let turns = record_turns(cx, &sidebar, false);
    let reads = catalogue(cx, &sidebar, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &sidebar,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    assert!(reads.borrow().is_empty(), "the shared catalogue is used");
    assert_eq!(turns.seen.borrow()[0].context.model, "gpt-4.1");
    cx.update(|cx| {
        let view = sidebar.read(cx);
        assert_eq!(
            view.notice.as_deref(),
            Some(
                "claude-opus-4.6 is not offered to list-account, so this prompt uses the Model field's model."
            )
        );
        assert_eq!(
            view.messages[0].note.as_deref(),
            Some(
                "Model: the Model field's model · as list-account · with 1 unresolved review thread as context"
            )
        );
    });
    // The section chat checks against the same catalogue.
    let section_turns = record_turns(cx, &section, false);
    inject(
        cx,
        section_handle,
        &section,
        injected(Some("gpt-4.1"), Some(LIST)),
    );
    assert_eq!(section_turns.seen.borrow()[0].context.model, "gpt-4.1");
}

#[gpui_kit::test]
fn a_catalogue_that_cannot_be_read_gives_way_to_the_model_field(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    let reads = catalogue(cx, &view, None);
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    assert_eq!(*reads.borrow(), [LIST]);
    assert_eq!(turns.seen.borrow()[0].context.model, "gpt-4.1");
    cx.update(|cx| {
        assert_eq!(
            view.read(cx).notice.as_deref(),
            Some(
                "The models offered to list-account could not be checked, so this prompt uses the Model field's model."
            )
        );
    });
    // Without a model nothing is checked.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.new_conversation(cx);
            view.run = None;
        })
    });
    inject(cx, handle, &view, injected(Some("  "), Some(LIST)));
    assert_eq!(reads.borrow().len(), 1);
    assert_eq!(turns.seen.borrow()[1].context.model, "gpt-4.1");
}

#[gpui_kit::test]
fn a_draft_and_a_queued_prompt_are_never_replaced(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, true);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    let prompt = cx.update(|cx| view.read(cx).prompt.clone());
    cx.update_window(handle, |_, window, cx| {
        prompt.update(cx, |state, cx| state.set_value("Half-written", window, cx))
    })
    .unwrap();
    // The turn cannot start: the prompt waits in its own block.
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    assert_eq!(turns.seen.borrow().len(), 1);
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(prompt.read(cx).value(), "Half-written");
        assert_eq!(
            view.error.as_deref(),
            Some(Failure::InvalidContext.to_string().as_str())
        );
        assert_eq!(
            view.queued_state(),
            Some((PROMPT.into(), Some("claude-opus-4.6".into())))
        );
    });
    // A second prompt is refused; the first stays queued.
    let mut second = injected(None, Some(LIST));
    second.prompt = "A second prompt".into();
    inject(cx, handle, &view, second);
    assert_eq!(turns.seen.borrow().len(), 1);
    cx.update(|cx| {
        let view = view.read(cx);
        assert_eq!(prompt.read(cx).value(), "Half-written");
        assert_eq!(
            view.queued_state(),
            Some((PROMPT.into(), Some("claude-opus-4.6".into())))
        );
        assert_eq!(
            view.notice.as_deref(),
            Some("Another prompt is already queued. Send or discard it before sending a new one.")
        );
    });
}

#[gpui_kit::test]
fn a_started_injection_leaves_the_draft_and_a_busy_assistant_queues_the_next(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    let prompt = cx.update(|cx| view.read(cx).prompt.clone());
    cx.update_window(handle, |_, window, cx| {
        prompt.update(cx, |state, cx| state.set_value("Half-written", window, cx))
    })
    .unwrap();
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    assert_eq!(turns.seen.borrow().len(), 1);
    cx.update(|cx| assert_eq!(prompt.read(cx).value(), "Half-written"));
    // Still responding: Electron drops the prompt; native queues it.
    inject(cx, handle, &view, injected(None, Some(LIST)));
    assert_eq!(
        turns.seen.borrow().len(),
        1,
        "no second turn while one runs"
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.queued_state().is_some());
        assert!(view.notice.as_deref().unwrap().contains("still responding"));
    });
}

#[gpui_kit::test]
fn clear_drops_the_queued_prompt_so_no_later_send_carries_it(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, true);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    cx.update(|cx| view.update(cx, |view, cx| view.new_conversation(cx)));
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.queued_state().is_none());
        assert_eq!(
            view.prompt.read(cx).value(),
            "",
            "nothing was left in the box"
        );
    });
    // The queued block's Send does nothing now, and a typed message goes out
    // without the dropped prompt's context or model.
    let sent = Rc::new(RefCell::new(Vec::new()));
    let record = sent.clone();
    let temp = tempfile::tempdir().unwrap();
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.send_queued(window, cx);
            view.prompt
                .update(cx, |state, cx| state.set_value("Next question", window, cx));
            view.send_with(
                false,
                window,
                cx,
                |options, _| {
                    let started = copilot_assistant::start(RunOptions {
                        context: options.context.clone(),
                        prompt: options.prompt.clone(),
                        saved: false,
                        review: None,
                        backend: None,
                        executable: temp.path().join("never-start.exe"),
                        owned_directory: temp.path().join("must-remain-absent"),
                    })
                    .map(|(run, _driver)| (run, std::future::ready(())));
                    record.borrow_mut().push(options);
                    started
                },
                |_| {},
            );
        })
    })
    .unwrap();
    assert_eq!(
        turns.seen.borrow().len(),
        1,
        "only the refused first attempt"
    );
    let sent = sent.borrow();
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].prompt.contains("THREADCONTEXT"));
    assert!(sent[0].prompt.ends_with("User: Next question"));
    assert_eq!(sent[0].context.model, "gpt-4.1");
}
