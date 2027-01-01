//! Prompts another view sends into the assistant, as Electron's
//! `assistant:send-prompt` event does (AssistantPanel.tsx:31): the shell opens
//! the assistant and the prompt starts a turn there with the sender's model.
//! It is the assistant's own send path, so nothing else runs a chat turn.
//!
//! An injected turn keeps these invariants. J1 to J3 and J7 are enforced
//! here; J4 by the sender (`github_view::list_actions`) and checked here
//! again before an automatic send; J5 by `github_view::address_comments`.
//! J6 (page context only for its own account) is the typed turn's, in
//! `ChatView::conversation_prompt`:
//!
//! - **J1 Frozen payload.** At the click the sender captures the account,
//!   the pull request (repository, number, head), the prompt, the model and
//!   its fallback, and the review context. [`Payload`] holds them unchanged;
//!   nothing in it is read again from the GitHub view, the page the
//!   assistant shows or the assistant's fields. The catalogue lookup only
//!   chooses between the two frozen models.
//! - **J2 No live context.** An injected turn's request is the default
//!   preamble, this conversation's own history (which runs as the payload's
//!   account, or the turn is refused) and the payload. It never carries the
//!   sidebar's page context or anything else derived from the current view.
//! - **J3 Queued until submitted.** The payload leaves the queue only when
//!   the run reports that the Copilot session accepted the prompt; it then
//!   adds exactly one history entry. A failure before that (sign-in, session,
//!   start, cancellation) puts it back in the queue unchanged and adds no
//!   history, so a retry never carries earlier copies.
//! - **J4 One generation per click.** Each click has a generation that any
//!   route, list or account change or leaving the view invalidates; a read
//!   that completes under an older one does nothing. Here, a catalogue
//!   lookup for a payload that was discarded meanwhile does nothing, and
//!   one that completes after its click was invalidated drops the payload
//!   with a notice instead of sending it.
//! - **J5 Nothing empty.** A payload is only sent when it carries at least
//!   one unresolved thread.
//! - **J7 History bound to its account.** Every history entry records the
//!   account it was produced under, and a request carries only the entries
//!   of the account it runs as. The Account field is locked while a payload
//!   is queued, submitting or not yet reconciled, and once the conversation
//!   has turns.
//!
//! Electron sends the prompt at once and leaves the message box alone. Native
//! does the same; a payload that cannot start yet waits in its own queued
//! block above the box, never in it, so a draft is never replaced, and a
//! second payload is refused while one waits.
use super::{ChatView, premium_badge};
use crate::runtime::Runtime;
use crate::zoom::zpx;
use buddy_core::copilot_assistant::{self, RunHandle, RunOptions};
use buddy_core::copilot_backend::RecordOptions;
use buddy_core::copilot_models::Model;
use buddy_core::copilot_runs::Failure;
use futures::future::BoxFuture;
use gpui_kit::StatefulInteractiveElement as _;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement, Styled, Window, div,
};
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// What a sender captures at the click (J1), in Electron's event detail
/// `{ prompt, model }` plus what native adds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssistantPrompt {
    /// J4: the click that produced it. Invalidating the click on the sender's
    /// side ends it here too: it is checked again before an automatic send.
    pub origin: Option<Origin>,
    /// The turn's text, shown in the conversation as the user's message.
    pub prompt: String,
    /// The model for this turn only, as Electron's `sendMessage(prompt,
    /// model)` uses it.
    pub model: Option<String>,
    /// The model used when the account is not offered `model`, or it cannot
    /// be checked. `None` takes the Model field's as the payload arrives.
    pub fallback_model: Option<String>,
    /// The GitHub account that read `context`; the turn runs as exactly this
    /// account or is not sent. `None` takes the account field's as the
    /// payload arrives.
    pub account: Option<String>,
    /// What the payload is about, such as `owner/repo #8 at abc1234`.
    pub subject: Option<String>,
    /// Read by the model after the prompt, on this and later turns; the
    /// conversation does not show it.
    pub context: Option<String>,
    /// What `context` holds, in words, for the line under the turn.
    pub context_label: Option<String>,
}

/// J4: the click a payload or read belongs to. The sender's generation is
/// shared: invalidating the click bumps it, and anything holding this
/// `Origin` sees the click is no longer current.
#[derive(Clone)]
pub(crate) struct Origin {
    generation: Arc<AtomicU64>,
    value: u64,
}

impl Origin {
    pub(crate) fn new(generation: &Arc<AtomicU64>) -> Self {
        Self {
            generation: generation.clone(),
            value: generation.load(Ordering::SeqCst),
        }
    }

    pub(crate) fn current(&self) -> bool {
        self.generation.load(Ordering::SeqCst) == self.value
    }
}

impl std::fmt::Debug for Origin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Origin")
            .field("current", &self.current())
            .finish()
    }
}

impl PartialEq for Origin {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.generation, &other.generation) && self.value == other.value
    }
}

impl Eq for Origin {}

/// The model catalogue each account was last offered, loaded by any chat:
/// the Copilot section's Load available models fills it for the sidebar too.
#[derive(Default)]
pub(crate) struct ModelCatalogue(HashMap<String, Vec<Model>>);

impl gpui_kit::Global for ModelCatalogue {}

impl ModelCatalogue {
    pub(crate) fn store(cx: &mut App, account: &str, models: Vec<Model>) {
        cx.default_global::<Self>()
            .0
            .insert(account.to_ascii_lowercase(), models);
    }

    pub(crate) fn get(cx: &App, account: &str) -> Option<Vec<Model>> {
        cx.try_global::<Self>()?
            .0
            .get(&account.to_ascii_lowercase())
            .cloned()
    }

    fn offers(cx: &App, account: &str, model: &str) -> Option<bool> {
        cx.try_global::<Self>()?
            .0
            .get(&account.to_ascii_lowercase())
            .map(|models| models.iter().any(|offered| offered.id == model))
    }
}

/// Reads an account's model catalogue; tests replace it.
pub(crate) type Loader = Rc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<Model>, &'static str>>>;

pub(super) fn loader() -> Loader {
    Rc::new(|account| Box::pin(async move { buddy_core::copilot_models::list(&account).await }))
}

/// Starts a queued payload's turn; tests replace it.
pub(crate) type Starter =
    Rc<dyn Fn(RunOptions, &RecordOptions) -> Result<(RunHandle, BoxFuture<'static, ()>), Failure>>;

pub(super) fn starter() -> Starter {
    Rc::new(|options: RunOptions, record: &RecordOptions| {
        copilot_assistant::start_with(options, record.clone())
            .map(|(run, driver)| (run, Box::pin(driver) as BoxFuture<'static, ()>))
    })
}

/// J1: everything an injected turn sends, fixed when it arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Payload {
    pub prompt: String,
    pub requested: Option<String>,
    pub fallback: String,
    pub account: String,
    pub subject: Option<String>,
    pub context: Option<String>,
    pub context_label: Option<String>,
}

enum ModelChoice {
    /// The account's catalogue is being read before the model is chosen.
    Checking,
    /// One of the payload's two models.
    Chosen(String),
}

/// A payload waiting for its turn, or for the session to accept it.
pub(super) struct Pending {
    id: u64,
    payload: Payload,
    choice: ModelChoice,
    /// A run carrying it has started; J3 keeps it queued until accepted.
    pub(super) submitting: bool,
    /// The generation of the run carrying it. Only that run answers for it:
    /// a later run never reports this payload accepted or refused.
    pub(super) run: Option<uuid::Uuid>,
    /// A run ended without proving the prompt never left: Copilot may have
    /// it, so it is never sent again; only Discard is offered.
    unknown: bool,
    /// J4: the click that produced it, checked before an automatic send.
    origin: Option<Origin>,
}

/// What became of a payload handed to the assistant, for the sender to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum InjectOutcome {
    /// A turn carrying it started.
    Started,
    /// It waits in the queued block (its model is being checked, the
    /// assistant is busy, or its turn could not start).
    Queued,
    /// Another payload already waits; this one was not taken.
    Refused,
    /// Its click was invalidated before it could be sent; it was dropped.
    Dropped,
}

/// What a queued turn sends: only the frozen payload (J1, J2).
pub(super) struct Turn {
    pub(super) prompt: String,
    pub(super) model: String,
    pub(super) context: Option<String>,
}

impl Pending {
    /// The turn, when its model is chosen and this conversation runs as the
    /// payload's account.
    pub(super) fn turn(&self, conversation_account: &str) -> Option<Turn> {
        let ModelChoice::Chosen(model) = &self.choice else {
            return None;
        };
        if self.submitting
            || self.unknown
            || !self
                .payload
                .account
                .eq_ignore_ascii_case(conversation_account)
        {
            return None;
        }
        Some(Turn {
            prompt: self.payload.prompt.trim().to_string(),
            model: model.clone(),
            context: self.payload.context.clone(),
        })
    }

    /// The line shown under the turn and in the queued block.
    pub(super) fn note(&self) -> String {
        let model = match (&self.choice, &self.payload.requested) {
            (ModelChoice::Checking, Some(requested)) => format!("checking {requested}…"),
            (ModelChoice::Chosen(model), _) => model.clone(),
            (ModelChoice::Checking, None) => self.payload.fallback.clone(),
        };
        let mut note = format!("Model: {model} · as {}", self.payload.account);
        if let Some(label) = &self.payload.context_label {
            note.push_str(&format!(" · with {label} as context"));
        }
        note
    }
}

/// What a run carrying the queued payload reports (J3). `accepted` is the
/// run's own record that the session accepted the prompt, kept for good, so
/// it holds however the run's updates were merged.
pub(crate) struct Submission {
    pub accepted: bool,
    /// The prompt was handed to the session's send, so a run that ends
    /// without acceptance cannot prove it never reached Copilot.
    pub dispatched: bool,
    pub busy: bool,
    pub failure: Option<Failure>,
}

impl Submission {
    fn of(run: &RunHandle) -> Self {
        let snapshot = run.snapshot();
        Self {
            accepted: run.accepted() || !snapshot.output.is_empty(),
            dispatched: run.dispatched(),
            busy: snapshot.busy,
            failure: snapshot.failure,
        }
    }
}

impl ChatView {
    /// Queue another view's payload and send it at once if the assistant can
    /// take it. A payload already waiting is never replaced.
    pub(crate) fn inject(
        &mut self,
        prompt: AssistantPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> InjectOutcome {
        if self.injected.is_some() {
            self.notice = Some(
                "Another prompt is already queued. Send or discard it before sending a new one."
                    .into(),
            );
            cx.notify();
            return InjectOutcome::Refused;
        }
        // A closed assistant has not been drawn yet: start from the account
        // and model a new conversation would show.
        self.apply_defaults(window, cx);
        let busy = self.run.as_ref().is_some_and(|run| run.snapshot().busy);
        let account = prompt
            .account
            .unwrap_or_else(|| self.account.read(cx).value().trim().to_string());
        // A conversation not yet started switches to the payload's account.
        // One under way keeps its account; the send then refuses rather than
        // run as another account.
        if self.messages.is_empty()
            && self.review.is_none()
            && !busy
            && !self
                .account
                .read(cx)
                .value()
                .trim()
                .eq_ignore_ascii_case(&account)
        {
            let account = account.clone();
            self.account
                .update(cx, |state, cx| state.set_value(account, window, cx));
        }
        let requested = prompt
            .model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty());
        let fallback = prompt
            .fallback_model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty())
            .unwrap_or_else(|| self.model.read(cx).value().trim().to_string());
        self.inject_seq += 1;
        self.injected = Some(Pending {
            id: self.inject_seq,
            choice: match &requested {
                Some(_) => ModelChoice::Checking,
                None => ModelChoice::Chosen(fallback.clone()),
            },
            payload: Payload {
                prompt: prompt.prompt,
                requested,
                fallback,
                account,
                subject: prompt.subject,
                context: prompt.context,
                context_label: prompt.context_label,
            },
            submitting: false,
            run: None,
            unknown: false,
            origin: prompt.origin,
        });
        self.error = None;
        self.notice = None;
        self.choose_model(window, cx);
        cx.notify();
        match &self.injected {
            Some(pending) if !pending.submitting => InjectOutcome::Queued,
            Some(_) => InjectOutcome::Started,
            // Nothing is accepted synchronously: its click had ended.
            None => InjectOutcome::Dropped,
        }
    }

    /// Check the requested model against the account's catalogue, read once
    /// if no chat has loaded it, then send. A model the catalogue does not
    /// list, or one that cannot be checked, gives way to the frozen fallback.
    fn choose_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.injected else {
            return;
        };
        let (id, account) = (pending.id, pending.payload.account.clone());
        let ModelChoice::Checking = pending.choice else {
            self.send_if_current(window, cx);
            return;
        };
        let requested = pending.payload.requested.clone().unwrap_or_default();
        if let Some(offered) = ModelCatalogue::offers(cx, &account, &requested) {
            self.chosen(id, Some(offered), window, cx);
            return;
        }
        if account.is_empty() || !cx.has_global::<Runtime>() {
            self.chosen(id, None, window, cx);
            return;
        }
        let rx = Runtime::global(cx).spawn((self.catalogue)(account.clone()));
        cx.spawn_in(window, async move |this, cx| {
            let result = rx.await;
            this.update_in(cx, |this, window, cx| {
                let offered = match result {
                    Ok(Ok(models)) => {
                        let offered = models.iter().any(|model| model.id == requested);
                        ModelCatalogue::store(cx, &account, models);
                        Some(offered)
                    }
                    _ => None,
                };
                this.chosen(id, offered, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn chosen(
        &mut self,
        id: u64,
        offered: Option<bool>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // J4: the payload was discarded or replaced while its catalogue loaded.
        let Some(pending) = self.injected.as_mut().filter(|pending| pending.id == id) else {
            return;
        };
        let payload = &pending.payload;
        let requested = payload.requested.clone().unwrap_or_default();
        let shown = if payload.account.is_empty() {
            "this account".to_string()
        } else {
            payload.account.clone()
        };
        let fallback = payload.fallback.clone();
        pending.choice = match offered {
            Some(true) => ModelChoice::Chosen(requested),
            Some(false) => {
                self.notice = Some(format!(
                    "{requested} is not offered to {shown}, so this prompt uses {fallback}."
                ));
                ModelChoice::Chosen(fallback)
            }
            None => {
                self.notice = Some(format!(
                    "The models offered to {shown} could not be checked, so this prompt uses {fallback}."
                ));
                ModelChoice::Chosen(fallback)
            }
        };
        self.send_if_current(window, cx);
    }

    /// J4: the automatic send, only while the click that produced the payload
    /// is current. One ended meanwhile (another list, account or refresh)
    /// drops the payload, with a notice.
    fn send_if_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let stale = self
            .injected
            .as_ref()
            .and_then(|pending| pending.origin.as_ref())
            .is_some_and(|origin| !origin.current());
        if stale {
            let subject = self
                .injected
                .take()
                .and_then(|pending| pending.payload.subject)
                .map(|subject| format!(" for {subject}"))
                .unwrap_or_default();
            self.notice = Some(format!(
                "The prompt{subject} was dropped: the pull request list changed before it could be sent. Choose Address Unresolved Comments again."
            ));
            cx.notify();
            return;
        }
        self.send_queued(window, cx);
    }

    /// Send the queued payload as its account, or keep it queued and say why.
    pub(super) fn send_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.injected else {
            return;
        };
        if pending.submitting || pending.unknown || matches!(pending.choice, ModelChoice::Checking)
        {
            return;
        }
        let required = pending.payload.account.clone();
        let shown = self.account.read(cx).value().trim().to_string();
        if !shown.eq_ignore_ascii_case(&required) {
            let shown = if shown.is_empty() {
                "no account".into()
            } else {
                shown
            };
            self.error = Some(format!(
                "This prompt carries data read as {required}, but this conversation runs as {shown}, so it was not sent. Clear the conversation and send the request again to run it as {required}."
            ));
            cx.notify();
            return;
        }
        if premium_badge::configured(&required, cx).is_none() {
            let required = if required.is_empty() {
                "No account".into()
            } else {
                required
            };
            self.error = Some(format!(
                "{required} is not a configured GitHub account, so this prompt was not sent."
            ));
            cx.notify();
            return;
        }
        let notice = self.notice.take();
        self.error = None;
        let start = self.starter.clone();
        self.send_turn(
            false,
            true,
            window,
            cx,
            move |options, record| start(options, record),
            Self::record_review_run,
        );
        let started = self
            .injected
            .as_ref()
            .is_some_and(|pending| pending.submitting);
        self.notice = if started || self.error.is_some() {
            notice
        } else {
            Some(notice.unwrap_or_else(|| {
                "The assistant is still responding. Send the queued prompt once the response finishes."
                    .into()
            }))
        };
        cx.notify();
    }

    /// J3: after each run update. An accepted payload leaves the queue as one
    /// history entry; a run that ended without acceptance hands it back.
    pub(crate) fn observe_injected(&mut self, cx: &mut Context<Self>) {
        let Some(submission) = self.carrying_run().map(Submission::of) else {
            return;
        };
        self.observe_submission(&submission, cx);
    }

    /// The run carrying the submitting payload: only that run answers for
    /// it, never one that started after it.
    pub(super) fn carrying_run(&self) -> Option<&RunHandle> {
        self.injected
            .as_ref()
            .filter(|pending| pending.submitting && pending.run == Some(self.generation))
            .and(self.run.as_ref())
    }

    /// Consumes the acceptance once: the payload leaves the queue as one
    /// history entry and is no longer submitting, so a later report finds
    /// nothing to do.
    pub(super) fn observe_submission(&mut self, snapshot: &Submission, cx: &mut Context<Self>) {
        if !self
            .injected
            .as_ref()
            .is_some_and(|pending| pending.submitting)
        {
            return;
        }
        if snapshot.accepted {
            let Some(pending) = self.injected.take() else {
                return;
            };
            self.messages.push(super::Message {
                user: true,
                partial: false,
                unconfirmed: false,
                text: pending.payload.prompt.trim().to_string(),
                note: Some(pending.note()),
                account: pending.payload.account.clone(),
                context: pending.payload.context,
            });
            cx.notify();
        } else if !snapshot.busy {
            // Resend only when the run proved the prompt never left: it was
            // not handed to the session's send. Anything later (a lost send
            // acknowledgement, an uncertain cancellation, a broken stream)
            // may have reached Copilot.
            let unknown = snapshot.dispatched;
            if let Some(pending) = &mut self.injected {
                pending.submitting = false;
                pending.run = None;
                pending.unknown = unknown;
            }
            // The run was not accepted: nothing of it is history.
            self.run = None;
            self.error = Some(if unknown {
                "Delivery of the queued prompt is unknown: Copilot may have received it. It will not be sent again; check the conversation, then discard it.".into()
            } else {
                snapshot.failure.map_or_else(
                    || "The queued prompt was not submitted. Send it again.".into(),
                    |failure| failure.to_string(),
                )
            });
            cx.notify();
        }
    }

    /// Shows `notice` ahead of any the assistant already shows.
    pub(crate) fn add_notice(&mut self, notice: String, cx: &mut Context<Self>) {
        self.notice = Some(match self.notice.take() {
            Some(shown) => format!("{notice} {shown}"),
            None => notice,
        });
        cx.notify();
    }

    /// Drops the queued payload, unless a run carrying it is under way.
    pub(super) fn discard_queued(&mut self, cx: &mut Context<Self>) {
        if self
            .injected
            .as_ref()
            .is_some_and(|pending| !pending.submitting)
        {
            self.injected = None;
            self.notice = None;
            self.error = None;
            cx.notify();
        }
    }

    /// The queued payload: what it is about, its model and context line, the
    /// prompt and its actions.
    pub(super) fn queued_block(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let pending = self.injected.as_ref()?;
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let waiting = pending.submitting || matches!(pending.choice, ModelChoice::Checking);
        let mut title = String::from(if pending.unknown {
            "Queued prompt · delivery unknown"
        } else if pending.submitting {
            "Queued prompt · sending"
        } else {
            "Queued prompt"
        });
        if let Some(subject) = &pending.payload.subject {
            title.push_str(" · ");
            title.push_str(subject);
        }
        Some(
            v_flex()
                .gap_1()
                .p_2()
                .border_1()
                .border_color(border)
                .rounded_md()
                .child(div().whitespace_normal().text_color(muted).child(title))
                .child(
                    div()
                        .whitespace_normal()
                        .text_sm()
                        .text_color(muted)
                        .child(pending.note()),
                )
                // The whole prompt shows once it is sent; here it scrolls,
                // so the block stays small beside the conversation.
                .child(
                    div()
                        .id("assistant-queued-prompt")
                        .max_h(zpx(84.0))
                        .overflow_y_scroll()
                        .whitespace_normal()
                        .child(pending.payload.prompt.clone()),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        // After a lost send acknowledgement it is never sent again.
                        .children((!pending.unknown).then(|| {
                            Button::new("assistant-send-queued")
                                .label("Send queued prompt")
                                .primary()
                                .disabled(busy || waiting)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.send_queued(window, cx)),
                                )
                        }))
                        .child(
                            Button::new("assistant-discard-queued")
                                .label("Discard")
                                .disabled(pending.submitting)
                                .on_click(cx.listener(|this, _, _, cx| this.discard_queued(cx))),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
impl ChatView {
    /// The queued payload and whether a run carrying it has started.
    pub(crate) fn queued_state(&self) -> Option<(Payload, bool)> {
        self.injected
            .as_ref()
            .map(|pending| (pending.payload.clone(), pending.submitting))
    }

    /// Tests start turns and read catalogues without the runtime.
    pub(crate) fn set_injection_hooks(&mut self, starter: Starter, catalogue: Loader) {
        self.starter = starter;
        self.catalogue = catalogue;
    }

    pub(crate) fn notice_text(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    /// The user's turns in the conversation.
    pub(crate) fn user_turns(&self) -> usize {
        self.messages.iter().filter(|message| message.user).count()
    }

    /// Reports `snapshot` as the running turn's state, as its updates do.
    pub(crate) fn report_run(&mut self, snapshot: &Submission, cx: &mut Context<Self>) {
        self.observe_submission(snapshot, cx);
    }

    /// The running turn finished, as a driven run would.
    pub(crate) fn finish_run(&mut self) {
        self.run = None;
    }

    /// The Clear button.
    pub(crate) fn clear_conversation(&mut self, cx: &mut Context<Self>) {
        self.new_conversation(cx);
    }

    /// The queued block's Send and Discard buttons.
    pub(crate) fn press_send_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.send_queued(window, cx);
    }

    pub(crate) fn press_discard_queued(&mut self, cx: &mut Context<Self>) {
        self.discard_queued(cx);
    }

    /// Types `text` and presses Send: a typed turn, started by the test
    /// starter. Returns whether it started.
    pub(crate) fn send_typed(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let text = text.to_string();
        self.prompt
            .update(cx, |state, cx| state.set_value(text, window, cx));
        let before = self.messages.len();
        let start = self.starter.clone();
        self.send_with(
            false,
            window,
            cx,
            move |options, record| start(options, record),
            Self::record_review_run,
        );
        self.messages.len() > before
    }

    /// Every chat's model catalogue is forgotten, as in a new session.
    pub(crate) fn forget_catalogue(&self, cx: &mut App) {
        cx.set_global(ModelCatalogue::default());
    }

    /// The Account field's text.
    pub(crate) fn account_text(&self, cx: &App) -> String {
        self.account.read(cx).value().trim().to_string()
    }

    /// Whether the Account field takes input now, as the drawn field does.
    pub(crate) fn account_editable(&self) -> bool {
        let busy = self.run.as_ref().is_some_and(|run| run.snapshot().busy);
        !self.account_locked(busy)
    }

    /// Types `account` into the Account field if it takes input, as the
    /// drawn field would; returns whether it did.
    pub(crate) fn type_account(
        &mut self,
        account: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.account_editable() {
            return false;
        }
        self.force_account(account, window, cx);
        true
    }

    /// Sets the Account field even while it is locked, as a broken lock would.
    pub(crate) fn force_account(
        &mut self,
        account: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let account = account.to_string();
        self.account
            .update(cx, |state, cx| state.set_value(account, window, cx));
    }

    /// Types `model` into the Model field.
    pub(crate) fn type_model(&mut self, model: &str, window: &mut Window, cx: &mut Context<Self>) {
        let model = model.to_string();
        self.model
            .update(cx, |state, cx| state.set_value(model, window, cx));
    }
}

#[cfg(test)]
#[path = "chat_inject_tests.rs"]
mod tests;
