use super::super::*;
use super::{AssistantPrompt, Loader, Origin, Starter, Submission};
use buddy_core::copilot_models::Model;
use buddy_core::copilot_runs::Failure;
use futures::future::BoxFuture;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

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

const PROMPT: &str = "Address the unresolved review comments on PR #7 in team/private.";
const CONTEXT: &str = "THREADCONTEXT src/lib.rs: please rename";
/// The list's account, which read the threads.
const LIST: &str = "list-account";
/// The sidebar's own account, from Settings.
const SIDEBAR: &str = "sidebar-account";
/// What the sidebar shows of the page; an injected turn never carries it.
const PAGE: &str = "PRIVATE-PAGE-DETAILS";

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

/// A chat, never drawn, as a closed assistant is; `sidebar` is the
/// assistant, showing a private page.
fn chat(
    cx: &mut gpui_kit::TestAppContext,
    sidebar: bool,
) -> (gpui_kit::AnyWindowHandle, Entity<ChatView>) {
    cx.foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::open_window(Default::default(), cx, move |window, cx| {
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
                            crate::assistant_context::AssistantContext {
                                summary: "Pull Request #9 in other/private".into(),
                                kind: "pr-detail",
                                details: PAGE.into(),
                                // Loaded as the sidebar's own account.
                                account: Some(SIDEBAR.into()),
                                multi_account: false,
                            },
                            cx,
                        );
                    }
                    view
                })
            })
        }))
        .unwrap()
}

fn injected(model: Option<&str>, account: Option<&str>) -> AssistantPrompt {
    AssistantPrompt {
        origin: None,
        prompt: PROMPT.into(),
        model: model.map(Into::into),
        fallback_model: Some("fallback-model".into()),
        account: account.map(Into::into),
        subject: Some("team/private #7 at abcdef0".into()),
        context: Some(CONTEXT.into()),
        context_label: Some("1 unresolved review thread (src/lib.rs)".into()),
    }
}

/// Every turn started, recorded; a started one stays busy and runs nothing.
struct Turns {
    seen: Rc<RefCell<Vec<RunOptions>>>,
    fail: Rc<std::cell::Cell<bool>>,
    _temp: Rc<tempfile::TempDir>,
}

fn record_turns(cx: &mut gpui_kit::TestAppContext, view: &Entity<ChatView>, fail: bool) -> Turns {
    let seen = Rc::new(RefCell::new(Vec::new()));
    let fails = Rc::new(std::cell::Cell::new(fail));
    let temp = Rc::new(tempfile::tempdir().unwrap());
    let (record, dir, failing) = (seen.clone(), temp.clone(), fails.clone());
    let starter: Starter = Rc::new(move |options: RunOptions, _: &RecordOptions| {
        let started = if failing.get() {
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
    Turns {
        seen,
        fail: fails,
        _temp: temp,
    }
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
                billing_multiplier: 1.0,
                is_disabled: false,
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

/// The session accepted the prompt.
fn accepted() -> Submission {
    Submission {
        accepted: true,
        dispatched: true,
        busy: true,
        failure: None,
    }
}

/// Sign-in failed before anything reached the session.
fn refused() -> Submission {
    Submission {
        accepted: false,
        dispatched: false,
        busy: false,
        failure: Some(Failure::AuthenticationRequired),
    }
}

fn report(cx: &mut gpui_kit::TestAppContext, view: &Entity<ChatView>, snapshot: Submission) {
    cx.update(|cx| view.update(cx, |view, cx| view.report_run(&snapshot, cx)));
}

#[gpui_kit::test]
fn an_injected_turn_sends_only_its_frozen_payload_as_its_account(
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
    {
        let seen = turns.seen.borrow();
        same!(seen.len(), 1, "one turn starts at once, as in Electron");
        let options = &seen[0];
        assert!(!options.saved, "Electron's assistant turn is not saved");
        // Not the sidebar's Settings account: the one that read the threads.
        same!(options.context.account, LIST);
        same!(options.context.model, "claude-opus-4.6");
        same!(
            *reads.borrow(),
            [LIST],
            "the model is checked for that account"
        );
        // J2: the default preamble and the payload; never the page shown.
        same!(
            options.prompt,
            format!("{DEFAULT_PREAMBLE}\nUser: {PROMPT}\n\n{CONTEXT}")
        );
        assert!(!options.prompt.contains(PAGE));
    }
    // J3: queued until the session accepts it.
    cx.update(|cx| {
        let view = view.read(cx);
        same!(view.user_turns(), 0);
        assert!(view.queued_state().unwrap().1, "submitting");
    });
    report(cx, &view, accepted());
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.queued_state().is_none());
        same!(view.user_turns(), 1);
        let message = &view.messages[0];
        same!(message.text, PROMPT, "the context is not shown");
        same!(
            message.note.as_deref(),
            Some(
                "Model: claude-opus-4.6 · as list-account · with 1 unresolved review thread (src/lib.rs) as context"
            )
        );
        // The model applies to this turn only, as Electron's per-message model.
        same!(view.model.read(cx).value(), "gpt-4.1");
        same!(view.prompt.read(cx).value(), "");
    });
    // Accepted again later does not add another entry.
    report(cx, &view, accepted());
    cx.update(|cx| same!(view.read(cx).user_turns(), 1));
}

/// J3: a run that ends before the session accepts the prompt hands it back
/// unchanged and adds nothing, so a retry carries no earlier copies.
#[gpui_kit::test]
fn a_failed_start_returns_the_payload_and_retries_never_accumulate(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    let queued = cx.update(|cx| view.read(cx).queued_state().unwrap().0);
    for attempt in 0..2 {
        report(cx, &view, refused());
        cx.update(|cx| {
            let view = view.read(cx);
            same!(
                view.queued_state(),
                Some((queued.clone(), false)),
                "{attempt}"
            );
            same!(view.user_turns(), 0);
            assert!(view.run.is_none());
            same!(
                view.error.as_deref(),
                Some(Failure::AuthenticationRequired.to_string().as_str())
            );
        });
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.send_queued(window, cx))
        })
        .unwrap();
    }
    // A start that fails at once keeps it too.
    report(cx, &view, refused());
    turns.fail.set(true);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.send_queued(window, cx))
    })
    .unwrap();
    cx.update(|cx| same!(view.read(cx).queued_state(), Some((queued.clone(), false))));
    turns.fail.set(false);
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.send_queued(window, cx))
    })
    .unwrap();
    report(cx, &view, accepted());
    let seen = turns.seen.borrow();
    same!(seen.len(), 5);
    for options in seen.iter() {
        same!(
            options.prompt.matches(CONTEXT).count(),
            1,
            "no earlier copies"
        );
        same!(options.context.account, LIST);
    }
    cx.update(|cx| same!(view.read(cx).user_turns(), 1));
}

#[gpui_kit::test]
fn a_conversation_under_another_account_never_sends_the_payload(cx: &mut gpui_kit::TestAppContext) {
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
                account: SIDEBAR.into(),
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
        "J1 never sent as another account"
    );
    cx.update(|cx| {
        let view = view.read(cx);
        same!(view.account.read(cx).value(), SIDEBAR);
        same!(
            view.error.as_deref(),
            Some(
                "This prompt carries data read as list-account, but this conversation runs as sidebar-account, so it was not sent. Clear the conversation and send the request again to run it as list-account."
            )
        );
        same!(view.queued_state().unwrap().0.account, LIST);
    });
    // An account that is not configured cannot run the turn either.
    cx.update(|cx| view.update(cx, |view, cx| view.new_conversation(cx)));
    inject(cx, handle, &view, injected(None, Some("unknown-account")));
    assert!(turns.seen.borrow().is_empty());
    cx.update(|cx| {
        same!(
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
    // The frozen fallback, not whatever the Model field shows.
    same!(turns.seen.borrow()[0].context.model, "fallback-model");
    cx.update(|cx| {
        same!(
            sidebar.read(cx).notice.as_deref(),
            Some(
                "claude-opus-4.6 is not offered to list-account, so this prompt uses fallback-model."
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
    same!(section_turns.seen.borrow()[0].context.model, "gpt-4.1");
}

#[gpui_kit::test]
fn a_catalogue_that_cannot_be_read_gives_way_to_the_frozen_fallback(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    let reads = catalogue(cx, &view, None);
    // The Model field changes after the payload arrived; it is not read.
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    same!(*reads.borrow(), [LIST]);
    same!(turns.seen.borrow()[0].context.model, "fallback-model");
    cx.update(|cx| {
        same!(
            view.read(cx).notice.as_deref(),
            Some(
                "The models offered to list-account could not be checked, so this prompt uses fallback-model."
            )
        );
    });
}

#[gpui_kit::test]
fn a_draft_and_a_queued_payload_are_never_replaced(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, true);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    let prompt = cx.update(|cx| view.read(cx).prompt.clone());
    cx.update_window(handle, |_, window, cx| {
        prompt.update(cx, |state, cx| state.set_value("Half-written", window, cx))
    })
    .unwrap();
    // The turn cannot start: the payload waits in its own block.
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    same!(turns.seen.borrow().len(), 1);
    let queued = cx.update(|cx| {
        let view = view.read(cx);
        same!(prompt.read(cx).value(), "Half-written");
        same!(
            view.error.as_deref(),
            Some(Failure::InvalidContext.to_string().as_str())
        );
        view.queued_state().unwrap()
    });
    // A second payload is refused; the first stays queued.
    let mut second = injected(None, Some(LIST));
    second.prompt = "A second prompt".into();
    inject(cx, handle, &view, second);
    same!(turns.seen.borrow().len(), 1);
    cx.update(|cx| {
        let view = view.read(cx);
        same!(prompt.read(cx).value(), "Half-written");
        same!(view.queued_state(), Some(queued.clone()));
        same!(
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
    report(cx, &view, accepted());
    same!(turns.seen.borrow().len(), 1);
    cx.update(|cx| same!(prompt.read(cx).value(), "Half-written"));
    // Still responding: Electron drops the prompt; native queues it.
    inject(cx, handle, &view, injected(None, Some(LIST)));
    same!(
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
fn clear_drops_the_queued_payload_so_no_later_send_carries_it(cx: &mut gpui_kit::TestAppContext) {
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
        same!(
            view.prompt.read(cx).value(),
            "",
            "nothing was left in the box"
        );
    });
    // The queued block's Send does nothing now, and a typed message goes out
    // without the dropped payload's context or model.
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
    same!(
        turns.seen.borrow().len(),
        1,
        "only the refused first attempt"
    );
    let sent = sent.borrow();
    same!(sent.len(), 1);
    assert!(!sent[0].prompt.contains("THREADCONTEXT"));
    assert!(sent[0].prompt.ends_with("User: Next question"));
    same!(sent[0].context.model, "gpt-4.1");
}

/// J3: the session acknowledged the prompt, then the stream closed before
/// any output; the run's updates merged, so the settled report is the only
/// one seen. Its acceptance is still the run's, so it is history, once.
#[gpui_kit::test]
fn an_acknowledgement_merged_into_the_closing_report_still_counts_once(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    let closed = Submission {
        accepted: true,
        dispatched: true,
        busy: false,
        failure: Some(Failure::IncompleteStream),
    };
    report(cx, &view, closed);
    report(
        cx,
        &view,
        Submission {
            accepted: true,
            dispatched: true,
            busy: false,
            failure: Some(Failure::IncompleteStream),
        },
    );
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.queued_state().is_none(), "never offered again");
        same!(view.user_turns(), 1);
    });
    same!(turns.seen.borrow().len(), 1);
}

/// J3: a lost send acknowledgement leaves delivery unknown: the payload is
/// never sent again; only Discard is offered.
#[gpui_kit::test]
fn a_send_whose_outcome_is_unknown_is_never_sent_again(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    report(
        cx,
        &view,
        Submission {
            accepted: false,
            dispatched: true,
            busy: false,
            failure: Some(Failure::SendUnknown),
        },
    );
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.send_queued(window, cx))
    })
    .unwrap();
    same!(turns.seen.borrow().len(), 1, "never sent again");
    cx.update(|cx| {
        let view = view.read(cx);
        same!(view.user_turns(), 0);
        assert!(view.queued_state().is_some());
        assert!(
            view.error
                .as_deref()
                .unwrap()
                .starts_with("Delivery of the queued prompt is unknown")
        );
    });
    cx.update_window(handle, |_, window, cx| {
        use gpui_kit::test::TestWindowExt as _;
        window.render_frame(cx);
        assert!(
            window.try_find("assistant-send-queued").is_none(),
            "no Send button"
        );
        assert!(window.try_find("assistant-discard-queued").is_some());
    })
    .unwrap();
    cx.update(|cx| view.update(cx, |view, cx| view.discard_queued(cx)));
    cx.update(|cx| assert!(view.read(cx).queued_state().is_none()));
}

/// J6: a typed turn carries the page on screen only when the page was
/// loaded as the account the conversation runs as.
#[gpui_kit::test]
fn a_typed_turn_carries_the_page_only_when_it_was_loaded_as_the_conversations_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    let typed = |cx: &mut gpui_kit::TestAppContext, text: &str| {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.send_typed(text, window, cx));
                view.finish_run();
            })
        })
        .unwrap();
    };
    // The conversation runs as A; the page on screen was loaded as B.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.apply_defaults(window, cx);
            view.account
                .update(cx, |state, cx| state.set_value(LIST, window, cx));
        })
    })
    .unwrap();
    typed(cx, "A follow-up");
    {
        let seen = turns.seen.borrow();
        let request = &seen[0];
        same!(request.context.account, LIST);
        assert!(!request.prompt.contains(PAGE), "nothing of B's page");
        assert!(
            !request.prompt.contains("other/private"),
            "not even its name"
        );
    }
    cx.update(|cx| {
        same!(
            view.read(cx).notice.as_deref(),
            Some(
                "This page was loaded as sidebar-account, so it was not shared with this conversation, which runs as list-account."
            )
        );
    });
    // The page is loaded as A now: it is included, as before.
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.set_sidebar_context(
                crate::assistant_context::AssistantContext {
                    summary: "Pull Request #9 in other/private".into(),
                    kind: "pr-detail",
                    details: PAGE.into(),
                    account: Some(LIST.to_uppercase()),
                    multi_account: false,
                },
                cx,
            )
        })
    });
    typed(cx, "Another follow-up");
    let seen = turns.seen.borrow();
    assert!(seen[1].prompt.contains(PAGE), "the account's own page");
    cx.update(|cx| assert!(view.read(cx).notice.is_none()));
}

/// J3: a run that ended without proving the prompt never left (here an
/// uncertain cancellation after the prompt went to the send) is never
/// resent; only Discard is offered. One that ended before the send is.
#[gpui_kit::test]
fn only_a_run_that_proved_the_prompt_never_left_offers_a_resend(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    report(
        cx,
        &view,
        Submission {
            accepted: false,
            dispatched: true,
            busy: false,
            failure: Some(Failure::CancellationUnknown),
        },
    );
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.send_queued(window, cx))
    })
    .unwrap();
    same!(turns.seen.borrow().len(), 1, "never sent again");
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(view.queued_state().is_some());
        assert!(
            view.error
                .as_deref()
                .unwrap()
                .starts_with("Delivery of the queued prompt is unknown")
        );
    });
    // Not dispatched: proven never to have left, so it may be sent again.
    cx.update(|cx| view.update(cx, |view, cx| view.new_conversation(cx)));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    report(
        cx,
        &view,
        Submission {
            accepted: false,
            dispatched: false,
            busy: false,
            failure: Some(Failure::CancellationUnknown),
        },
    );
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| view.send_queued(window, cx))
    })
    .unwrap();
    same!(turns.seen.borrow().len(), 3, "resent once");
}

/// J3: while a queued payload is submitting, a typed send waits; it never
/// replaces the run that carries the payload, and only that run answers.
#[gpui_kit::test]
fn a_typed_send_waits_while_a_queued_payload_is_submitting(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    // The injected run settled, but no update has reconciled it yet.
    cx.update(|cx| view.update(cx, |view, _| view.finish_run()));
    let started = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.send_typed("A follow-up", window, cx))
        })
        .unwrap();
    assert!(!started, "the typed send waits");
    same!(turns.seen.borrow().len(), 1);
    cx.update(|cx| {
        let view = view.read(cx);
        assert!(
            view.notice
                .as_deref()
                .unwrap()
                .starts_with("The assistant is still sending")
        );
        assert!(view.queued_state().unwrap().1, "still submitting");
        same!(view.user_turns(), 0);
    });
    // Only the run that carried it answers for it, never a later one.
    let temp = tempfile::tempdir().unwrap();
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            let (run, _driver) = copilot_assistant::start(RunOptions {
                context: buddy_core::copilot_runs::Context {
                    account: LIST.into(),
                    model: "gpt-4.1".into(),
                    review: None,
                },
                prompt: "Another turn".into(),
                saved: false,
                review: None,
                backend: None,
                executable: temp.path().join("never-start.exe"),
                owned_directory: temp.path().join("must-remain-absent"),
            })
            .unwrap();
            view.run = Some(run);
            assert!(
                view.carrying_run().is_some(),
                "the carrying run's generation"
            );
            view.generation = uuid::Uuid::new_v4();
            assert!(view.carrying_run().is_none(), "a later run never answers");
            view.observe_injected(cx);
            assert!(view.queued_state().unwrap().1, "untouched by another run");
        })
    });
}

/// `inject` tells the sender what became of its payload.
#[gpui_kit::test]
fn inject_reports_whether_the_payload_started_waits_or_was_refused(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    // The model is checked first: the payload waits.
    let reads = catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    let outcome = |cx: &mut gpui_kit::TestAppContext, prompt| {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.inject(prompt, window, cx))
        })
        .unwrap()
    };
    same!(
        outcome(cx, injected(Some("claude-opus-4.6"), Some(LIST))),
        InjectOutcome::Queued
    );
    same!(reads.borrow().len(), 1);
    // Another payload meanwhile is refused.
    same!(
        outcome(cx, injected(None, Some(LIST))),
        InjectOutcome::Refused
    );
    cx.run_until_parked();
    same!(turns.seen.borrow().len(), 1);
    // With the catalogue known, the turn starts at once.
    report(cx, &view, accepted());
    cx.update(|cx| view.update(cx, |view, _| view.finish_run()));
    same!(
        outcome(cx, injected(Some("claude-opus-4.6"), Some(LIST))),
        InjectOutcome::Started
    );
}

/// J7: a request carries only the history of the account it runs as, even
/// if the Account field were changed under a conversation.
#[gpui_kit::test]
fn a_request_carries_only_its_own_accounts_history(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    report(cx, &view, accepted());
    cx.update(|cx| {
        let view = view.read(cx);
        same!(view.messages[0].account, LIST, "J7 the entry's account");
        assert!(!view.account_editable(), "J7 a conversation with turns");
    });
    // A broken lock lets the field change: the typed turn as the sidebar's
    // account carries none of the list account's history.
    cx.update(|cx| view.update(cx, |view, _| view.finish_run()));
    let started = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.force_account(SIDEBAR, window, cx);
                view.send_typed("SIDEBAR-QUESTION", window, cx)
            })
        })
        .unwrap();
    assert!(started);
    {
        let seen = turns.seen.borrow();
        same!(seen.len(), 2);
        same!(seen[1].context.account, SIDEBAR);
        assert!(
            !seen[1].prompt.contains(CONTEXT),
            "J7 other account's history"
        );
        assert!(
            !seen[1].prompt.contains(PROMPT),
            "J7 other account's history"
        );
    }
    cx.update(|cx| {
        same!(view.read(cx).messages.last().unwrap().account, SIDEBAR);
        view.update(cx, |view, _| view.finish_run());
    });
    // Back as the list account, its own history returns, and not the other's.
    cx.update_window(handle, |_, window, cx| {
        view.update(cx, |view, cx| {
            view.force_account(LIST, window, cx);
            view.send_typed("LIST-QUESTION", window, cx)
        })
    })
    .unwrap();
    let seen = turns.seen.borrow();
    same!(seen.len(), 3);
    same!(seen[2].context.account, LIST);
    assert!(seen[2].prompt.contains(CONTEXT), "J7 own account's history");
    assert!(
        !seen[2].prompt.contains("SIDEBAR-QUESTION"),
        "J7 other account's history"
    );
}

/// J7: the Account field cannot change while a payload is queued,
/// submitting or not yet reconciled.
#[gpui_kit::test]
fn the_account_is_locked_while_a_payload_waits(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    cx.update(|cx| assert!(view.read(cx).account_editable(), "a new conversation"));
    let edit = |cx: &mut gpui_kit::TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.type_account(SIDEBAR, window, cx))
        })
        .unwrap()
    };
    // Queued, waiting for its model check.
    let outcome = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.inject(injected(Some("claude-opus-4.6"), Some(LIST)), window, cx)
            })
        })
        .unwrap();
    same!(outcome, InjectOutcome::Queued);
    assert!(!edit(cx), "J7 locked while queued");
    cx.run_until_parked();
    same!(turns.seen.borrow().len(), 1);
    // Submitting, then settled but not reconciled.
    assert!(!edit(cx), "J7 locked while submitting");
    cx.update(|cx| view.update(cx, |view, _| view.finish_run()));
    cx.update(|cx| {
        assert!(view.read(cx).queued_state().unwrap().1);
        assert!(
            !view.read(cx).account_editable(),
            "J7 locked until reconciled"
        );
    });
    same!(turns.seen.borrow()[0].context.account, LIST);
    // Returned unsent and discarded: the empty conversation unlocks again.
    report(cx, &view, refused());
    assert!(!edit(cx), "J7 locked while returned to the queue");
    cx.update(|cx| view.update(cx, |view, cx| view.press_discard_queued(cx)));
    assert!(edit(cx), "unlocked once nothing waits");
    cx.update(|cx| same!(view.read(cx).account.read(cx).value(), SIDEBAR));
}

/// J4: a payload whose click was invalidated before the automatic send is
/// dropped with a notice, whether the click had ended on arrival or while
/// the model was being checked.
#[gpui_kit::test]
fn a_payload_whose_click_ended_is_dropped_not_sent(cx: &mut gpui_kit::TestAppContext) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    let reads = catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    let generation = Arc::new(AtomicU64::new(0));
    let send = |cx: &mut gpui_kit::TestAppContext, model: Option<&str>| {
        let mut prompt = injected(model, Some(LIST));
        prompt.origin = Some(Origin::new(&generation));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.inject(prompt, window, cx))
        })
        .unwrap()
    };
    let dropped = |cx: &mut gpui_kit::TestAppContext| {
        cx.update(|cx| {
            let view = view.read(cx);
            assert!(view.queued_state().is_none(), "J4 dropped");
            same!(
                view.notice_text(),
                Some(
                    "The prompt for team/private #7 at abcdef0 was dropped: the pull request list changed before it could be sent. Choose Address Unresolved Comments again."
                )
            );
        })
    };
    // The model lookup completes after the click was invalidated.
    same!(send(cx, Some("claude-opus-4.6")), InjectOutcome::Queued);
    generation.fetch_add(1, Ordering::SeqCst);
    cx.run_until_parked();
    same!(reads.borrow().len(), 1, "the lookup ran");
    assert!(turns.seen.borrow().is_empty(), "J4 nothing sent");
    dropped(cx);
    // A click already ended on arrival: nothing is queued or sent.
    let stale = {
        let mut prompt = injected(None, Some(LIST));
        prompt.origin = Some(Origin::new(&generation));
        generation.fetch_add(1, Ordering::SeqCst);
        prompt
    };
    let outcome = cx
        .update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| view.inject(stale, window, cx))
        })
        .unwrap();
    same!(outcome, InjectOutcome::Dropped);
    cx.run_until_parked();
    assert!(turns.seen.borrow().is_empty(), "J4 nothing sent");
    dropped(cx);
    // A current click is sent.
    same!(send(cx, None), InjectOutcome::Started);
    same!(turns.seen.borrow().len(), 1);
}

#[gpui_kit::test]
fn injected_turn_starts_even_while_background_models_are_loading(
    cx: &mut gpui_kit::TestAppContext,
) {
    setup(cx);
    let (handle, view) = chat(cx, true);
    let turns = record_turns(cx, &view, false);
    catalogue(cx, &view, Some(&["claude-opus-4.6"]));
    cx.update(|cx| {
        view.update(cx, |view, _| {
            // Simulate concurrent auto-discovery in flight when the injected prompt resolves.
            view.models_loading = true;
        });
    });
    inject(
        cx,
        handle,
        &view,
        injected(Some("claude-opus-4.6"), Some(LIST)),
    );
    same!(
        turns.seen.borrow().len(),
        1,
        "injected prompt must not strand while models_loading is true"
    );
    same!(turns.seen.borrow()[0].context.model, "claude-opus-4.6");
}
