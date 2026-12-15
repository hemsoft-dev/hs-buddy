//! Seeded sequences of user actions and completions around Address
//! Unresolved Comments, checking the injected-turn invariants J1 to J7
//! (`copilot_view::chat::inject`) after every step. A plain generator keeps
//! each seed reproducible without another dependency.
use super::super::address_fixture::{Gates, Review, thread};
use super::super::tests::account;
use super::address_tests::{HEAD, list_view, listed, show, show_list};
use super::*;
use crate::copilot_view::chat::{
    AssistantPrompt, ChatView, InjectOutcome, Loader, Origin, Starter, Submission,
};
use buddy_core::copilot_assistant::{self as copilot_assistant, RunOptions};
use buddy_core::copilot_backend::RecordOptions;
use buddy_core::copilot_models::Model;
use buddy_core::copilot_runs::Failure;
use futures::future::BoxFuture;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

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

const PAGE: &str = "PRIVATE-PAGE-";
const TYPED: &str = "Typed question";

struct Harness {
    github: Entity<GitHubView>,
    chat: Entity<ChatView>,
    chat_window: gpui_kit::AnyWindowHandle,
    gates: Arc<Gates>,
    /// Emitted payloads, with whether their click was still current.
    emitted: Rc<RefCell<Vec<(AssistantPrompt, bool)>>>,
    /// Every payload ever emitted, for matching requests.
    payloads: Vec<AssistantPrompt>,
    /// Every request, with whether a press (not an automatic send) started
    /// it and whether the queued payload's click was then still current.
    requests: Rc<RefCell<Vec<(RunOptions, bool, bool)>>>,
    checked: usize,
    /// A press of Send, typed or queued, is starting a turn.
    manual: Rc<Cell<bool>>,
    /// The click of the payload the assistant holds.
    pending_origin: Rc<RefCell<Option<Origin>>>,
    fail_next: Rc<Cell<bool>>,
    /// The current click has not been invalidated.
    live: Rc<Cell<bool>>,
    /// Accepted submissions in the current conversation, in all and per
    /// account (lower case).
    accepted: usize,
    accepted_by: HashMap<String, usize>,
    /// The Account field changed while a payload was queued, submitting or
    /// not yet reconciled.
    edited_while_waiting: bool,
    /// Typed turns started in the current conversation.
    typed: usize,
    /// A typed turn started while an injected payload was submitting.
    typed_over_submission: bool,
    pages: usize,
    _temp: Rc<tempfile::TempDir>,
}

impl Harness {
    fn new(cx: &mut gpui_kit::TestAppContext) -> Self {
        let gates = Arc::new(Gates::default());
        let mut review = Review::new(vec![vec![
            thread("PRRT_done", true, &["RESOLVEDTEXT"]),
            thread("PRRT_open", false, &["Please rename the helper"]),
        ]]);
        review.gates = Some(gates.clone());
        let github = list_view(cx, Arc::new(review), 1);
        let (chat_window, chat) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                let mut config = Settings::global(cx).config.clone();
                config.copilot.premium_model = "premium-a".into();
                config.copilot.model = "fallback-a".into();
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        let requests = Rc::new(RefCell::new(Vec::new()));
        let fail_next = Rc::new(Cell::new(false));
        let temp = Rc::new(tempfile::tempdir().unwrap());
        let (record, failing, dir) = (requests.clone(), fail_next.clone(), temp.clone());
        let manual = Rc::new(Cell::new(false));
        let pending_origin: Rc<RefCell<Option<Origin>>> = Rc::new(RefCell::new(None));
        let (pressed, held_origin) = (manual.clone(), pending_origin.clone());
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
            let current = held_origin
                .borrow()
                .as_ref()
                .is_none_or(|origin| origin.current());
            record.borrow_mut().push((options, pressed.get(), current));
            started
        });
        let held = gates.clone();
        // Every other lookup fails, so it is not kept and a later payload
        // waits for its own lookup again (J4's window before the send).
        let lookups = Rc::new(Cell::new(0u32));
        let catalogue: Loader = Rc::new(move |_account| {
            let held = held.hold();
            let n = lookups.get();
            lookups.set(n + 1);
            Box::pin(async move {
                let _ = held.await;
                if n.is_multiple_of(2) {
                    return Err("Model discovery failed.");
                }
                Ok(vec![Model {
                    id: "premium-a".into(),
                    name: "Premium A".into(),
                    billing_multiplier: 1.0,
                    is_disabled: false,
                }])
            }) as BoxFuture<'static, Result<Vec<Model>, &'static str>>
        });
        cx.update(|cx| {
            chat.update(cx, |chat, cx| {
                chat.set_injection_hooks(starter, catalogue);
                chat.set_sidebar_context(page(0), cx);
            })
        });
        let emitted = Rc::new(RefCell::new(Vec::new()));
        let live = Rc::new(Cell::new(false));
        cx.update(|cx| {
            let (emitted, live) = (emitted.clone(), live.clone());
            cx.subscribe(&github, move |_, event: &GitHubEvent, _| {
                if let GitHubEvent::SendAssistantPrompt(prompt) = event {
                    emitted
                        .borrow_mut()
                        .push((prompt.clone(), live.replace(false)));
                }
            })
            .detach();
        });
        Self {
            github,
            chat,
            chat_window,
            gates,
            emitted,
            payloads: Vec::new(),
            requests,
            checked: 0,
            manual,
            pending_origin,
            fail_next,
            live,
            accepted: 0,
            accepted_by: HashMap::new(),
            edited_while_waiting: false,
            typed: 0,
            typed_over_submission: false,
            pages: 0,
            _temp: temp,
        }
    }

    fn click(&mut self, cx: &mut gpui_kit::TestAppContext) {
        let started = cx.update(|cx| {
            self.github.update(cx, |view, cx| {
                let pull = listed(view);
                let enabled = view
                    .menu_entries(&pull)
                    .iter()
                    .any(|entry| entry.action == RowAction::AddressComments && entry.enabled);
                if enabled {
                    let open = view.row_target(&pull).unwrap();
                    view.run_row_action(&open, RowAction::AddressComments, cx);
                }
                enabled
            })
        });
        if started {
            self.live.set(true);
        }
    }

    /// J4: any of these ends the current click.
    fn invalidate(
        &mut self,
        cx: &mut gpui_kit::TestAppContext,
        change: impl FnOnce(&mut GitHubView, &mut Context<GitHubView>),
    ) {
        cx.update(|cx| self.github.update(cx, change));
        self.live.set(false);
    }

    fn submitting(&self, cx: &mut gpui_kit::TestAppContext) -> Option<bool> {
        cx.update(|cx| {
            self.chat
                .read(cx)
                .queued_state()
                .map(|(_, submitting)| submitting)
        })
    }

    fn step(&mut self, action: u64, cx: &mut gpui_kit::TestAppContext) {
        match action {
            // A click, or a second click while one is under way.
            0 | 1 => self.click(cx),
            // Another account's list.
            2 => self.invalidate(cx, |view, cx| {
                let other = if view.account == Some(account("First")) {
                    "Second"
                } else {
                    "First"
                };
                view.active = false;
                view.change_account(Some(account(other)), cx);
                view.navigate(Route::Pulls(PrMode::NeedsReview), cx);
                view.active = true;
                show(view, 1);
            }),
            // Another list, then back to it.
            3 => self.invalidate(cx, |view, cx| {
                show_list(view, PrMode::MyPrs, cx);
                show_list(view, PrMode::NeedsReview, cx);
            }),
            // Another section, then GitHub again.
            4 => self.invalidate(cx, |view, cx| {
                view.set_active(false, cx);
                view.active = true;
            }),
            // Another page, and everything a frozen payload must not read.
            5 => {
                self.pages += 1;
                let n = self.pages;
                cx.update(|cx| {
                    let mut config = Settings::global(cx).config.clone();
                    config.copilot.premium_model = format!("premium-{n}");
                    config.copilot.model = format!("fallback-{n}");
                    cx.set_global(Settings::new(config));
                });
                cx.update_window(self.chat_window, |_, window, cx| {
                    self.chat.update(cx, |chat, cx| {
                        chat.set_sidebar_context(page(n), cx);
                        chat.type_model(&format!("typed-{n}"), window, cx);
                    })
                })
                .unwrap();
            }
            // A held read or catalogue lookup completes.
            6 | 7 => {
                self.gates.release();
            }
            // The run fails before the session accepts the prompt, or the
            // queued block's Send starts one that fails at once.
            8 => {
                self.fail_next.set(true);
                let before = cx.update(|cx| self.chat.read(cx).queued_state());
                match self.submitting(cx) {
                    Some(true) => {
                        let refused = Submission {
                            accepted: false,
                            dispatched: false,
                            busy: false,
                            failure: Some(Failure::AuthenticationRequired),
                        };
                        cx.update(|cx| {
                            self.chat
                                .update(cx, |chat, cx| chat.report_run(&refused, cx))
                        });
                        // J3: back in the queue unchanged.
                        let after = cx.update(|cx| self.chat.read(cx).queued_state());
                        let (payload, _) = before.unwrap();
                        same!(after, Some((payload, false)));
                    }
                    Some(false) => self.press_send(cx),
                    None => {}
                }
            }
            // The session accepts the prompt and the turn finishes, or the
            // queued block's Send starts one.
            9 => {
                self.fail_next.set(false);
                match self.submitting(cx) {
                    Some(true) => {
                        let account =
                            cx.update(|cx| self.chat.read(cx).queued_state().unwrap().0.account);
                        let accepted = Submission {
                            accepted: true,
                            dispatched: true,
                            busy: true,
                            failure: None,
                        };
                        cx.update(|cx| {
                            self.chat.update(cx, |chat, cx| {
                                chat.report_run(&accepted, cx);
                                chat.finish_run();
                            })
                        });
                        self.accepted += 1;
                        *self
                            .accepted_by
                            .entry(account.to_ascii_lowercase())
                            .or_default() += 1;
                    }
                    Some(false) => self.press_send(cx),
                    None => {}
                }
            }
            10 => {
                cx.update(|cx| self.chat.update(cx, |chat, cx| chat.clear_conversation(cx)));
                self.accepted = 0;
                self.accepted_by.clear();
                self.typed = 0;
            }
            // A typed question, sent with whatever page is on screen (J6).
            12 => self.typed_send(cx),
            // The injected run settles, and a typed question arrives before
            // any update reconciles it (J3).
            13 => {
                if self.submitting(cx) == Some(true) {
                    cx.update(|cx| self.chat.update(cx, |chat, _| chat.finish_run()));
                    self.typed_send(cx);
                }
            }
            // The injected run settles and, before any update reconciles it,
            // the Account field is edited (J7); at other times, an edit.
            14 => {
                if self.submitting(cx) == Some(true) {
                    cx.update(|cx| self.chat.update(cx, |chat, _| chat.finish_run()));
                }
                let waiting = cx.update(|cx| self.chat.read(cx).queued_state().is_some());
                let edited = cx
                    .update_window(self.chat_window, |_, window, cx| {
                        self.chat.update(cx, |chat, cx| {
                            let other = if chat.account_text(cx) == "First" {
                                "Second"
                            } else {
                                "First"
                            };
                            chat.type_account(other, window, cx)
                        })
                    })
                    .unwrap();
                self.edited_while_waiting |= edited && waiting;
            }
            _ => cx.update(|cx| {
                self.chat
                    .update(cx, |chat, cx| chat.press_discard_queued(cx))
            }),
        }
        cx.run_until_parked();
        self.deliver(cx);
        cx.run_until_parked();
    }

    /// Types a question and sends it; it counts when it started.
    fn typed_send(&mut self, cx: &mut gpui_kit::TestAppContext) {
        let submitting = self.submitting(cx) == Some(true);
        self.pages += 1;
        let text = format!("{TYPED} {}", self.pages);
        self.manual.set(true);
        let started = cx
            .update_window(self.chat_window, |_, window, cx| {
                self.chat.update(cx, |chat, cx| {
                    let started = chat.send_typed(&text, window, cx);
                    if started {
                        chat.finish_run();
                    }
                    started
                })
            })
            .unwrap();
        self.manual.set(false);
        self.typed += usize::from(started);
        self.typed_over_submission |= started && submitting;
    }

    fn press_send(&mut self, cx: &mut gpui_kit::TestAppContext) {
        self.manual.set(true);
        cx.update_window(self.chat_window, |_, window, cx| {
            self.chat
                .update(cx, |chat, cx| chat.press_send_queued(window, cx))
        })
        .unwrap();
        self.manual.set(false);
    }

    /// The shell hands each emitted payload to the assistant.
    fn deliver(&mut self, cx: &mut gpui_kit::TestAppContext) {
        let emitted: Vec<_> = self.emitted.borrow_mut().drain(..).collect();
        for (prompt, live) in emitted {
            // J4: only a current click's read sends.
            assert!(live, "a stale completion emitted a payload");
            // J5: a payload carries at least one unresolved thread.
            assert!(
                prompt
                    .context
                    .as_deref()
                    .is_some_and(|context| context.contains("Please rename the helper"))
            );
            self.payloads.push(prompt.clone());
            let origin = prompt.origin.clone();
            // The starter reads the held payload's click when it is queued
            // at once, so it is recorded first; a refused one changes nothing.
            let previous = self.pending_origin.replace(origin);
            let outcome = cx
                .update_window(self.chat_window, |_, window, cx| {
                    self.chat
                        .update(cx, |chat, cx| chat.inject(prompt, window, cx))
                })
                .unwrap();
            if outcome == InjectOutcome::Refused {
                self.pending_origin.replace(previous);
            }
        }
    }

    fn check(&mut self, cx: &mut gpui_kit::TestAppContext, trace: &str) {
        let requests = self.requests.borrow();
        for (request, manual, current) in &requests[self.checked..] {
            // J6: a page is in a request only when it was loaded as the
            // account the request runs as.
            for shown in request.prompt.split(PAGE).skip(1) {
                let page_account = shown.split_whitespace().next().unwrap_or_default();
                assert!(
                    page_account.eq_ignore_ascii_case(&request.context.account),
                    "{trace}: J6 a page went into a request run as another account"
                );
            }
            let last = request.prompt.rsplit("\nUser: ").next().unwrap_or_default();
            // J7: the history a request carries is its own account's only.
            let own = self
                .accepted_by
                .get(&request.context.account.to_ascii_lowercase())
                .copied()
                .unwrap_or_default();
            let copies = request.prompt.matches("Please rename the helper").count();
            if last.starts_with(TYPED) {
                // A typed turn's history: one entry per acceptance.
                same!(copies, own, "{trace}: J7 typed history of its own account");
                continue;
            }
            // J4: an automatic send only while its click is current.
            assert!(
                *manual || *current,
                "{trace}: J4 a stale click's payload was sent automatically"
            );
            // J1 and J2: each request is exactly one frozen payload, run as
            // its account, with nothing from the page shown.
            let frozen = self.payloads.iter().any(|payload| {
                request.prompt.ends_with(&format!(
                    "User: {}\n\n{}",
                    payload.prompt,
                    payload.context.as_deref().unwrap()
                )) && Some(&request.context.account) == payload.account.as_ref()
                    && (Some(&request.context.model) == payload.model.as_ref()
                        || Some(&request.context.model) == payload.fallback_model.as_ref())
            });
            assert!(frozen, "{trace}: J1 a request left its frozen payload");
            assert!(
                !request.prompt.contains(PAGE),
                "{trace}: J2 live page context"
            );
            assert!(
                request.prompt.contains(HEAD),
                "{trace}: J1 the clicked head"
            );
            assert!(
                !request.prompt.contains("RESOLVEDTEXT"),
                "{trace}: J1 a resolved thread"
            );
            // J3 and J7: one history entry per acceptance as its account.
            same!(copies, own + 1, "{trace}: J7 history copies");
        }
        self.checked = requests.len();
        drop(requests);
        assert!(
            !self.typed_over_submission,
            "{trace}: J3 a typed turn replaced a run carrying a payload"
        );
        assert!(
            !self.edited_while_waiting,
            "{trace}: J7 the account changed while a payload waited"
        );
        cx.update(|cx| {
            let chat = self.chat.read(cx);
            same!(
                chat.user_turns(),
                self.accepted + self.typed,
                "{trace}: J3 one entry per acceptance or typed turn"
            );
        });
    }
}

/// A page loaded as First or Second in turn; its text names that account.
fn page(n: usize) -> crate::assistant_context::AssistantContext {
    let account = if n.is_multiple_of(2) {
        "First"
    } else {
        "Second"
    };
    crate::assistant_context::AssistantContext {
        summary: format!("Pull Request #{n} in other/private"),
        kind: "pr-detail",
        details: format!("{PAGE}{account} {n}"),
        account: Some(account.into()),
        multi_account: false,
    }
}

impl Harness {
    /// Completes everything still held (stale reads still do nothing), then
    /// starts a new conversation.
    fn settle(&mut self, cx: &mut gpui_kit::TestAppContext, trace: &str) {
        while self.gates.waiting() > 0 {
            self.gates.release();
            cx.run_until_parked();
            self.deliver(cx);
            cx.run_until_parked();
            self.check(cx, trace);
        }
        self.step(10, cx);
        self.live.set(false);
        self.check(cx, trace);
        // The next seed starts as a new session, before any catalogue read.
        cx.update(|cx| self.chat.update(cx, |chat, cx| chat.forget_catalogue(cx)));
    }
}

#[gpui_kit::test]
fn injected_turns_keep_j1_to_j7_through_seeded_sequences(cx: &mut gpui_kit::TestAppContext) {
    let mut harness = Harness::new(cx);
    for seed in 1..=24u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut trace = format!("seed {seed}:");
        for _ in 0..40 {
            let action = rng.below(15);
            trace.push_str(&format!(" {action}"));
            harness.step(action, cx);
            harness.check(cx, &trace);
        }
        harness.settle(cx, &trace);
    }
    // The sequences reached every outcome they check.
    assert!(!harness.payloads.is_empty(), "no payload was ever sent");
    assert!(harness.checked > 0, "no turn was ever started");
}
