//! Prompts another view sends into the assistant, as Electron's
//! `assistant:send-prompt` event does (AssistantPanel.tsx:31): the shell opens
//! the assistant and the prompt starts a turn there with the sender's model.
//! It is the assistant's own send path, so nothing else runs a chat turn.
//!
//! Electron sends the prompt at once and leaves the message box alone. Native
//! does the same; a prompt that cannot start its turn yet waits in its own
//! queued block above the box, never in it, so a draft is never replaced.
use super::{ChatView, premium_badge};
use crate::runtime::Runtime;
use buddy_core::copilot_assistant::{self, RunHandle, RunOptions};
use buddy_core::copilot_backend::RecordOptions;
use buddy_core::copilot_models::Model;
use buddy_core::copilot_runs::Failure;
use futures::future::BoxFuture;
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::{App, Context, IntoElement, ParentElement, Styled, Window, div};
use std::collections::HashMap;
use std::rc::Rc;

/// Electron's event detail, `{ prompt, model }`, the account that read what
/// the prompt carries, and the context native adds because its assistant has
/// no tools to read GitHub itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssistantPrompt {
    /// The turn's text, shown in the conversation as the user's message.
    pub prompt: String,
    /// The model for this turn only, as Electron's `sendMessage(prompt,
    /// model)` uses it. `None` or empty keeps the Model field's model.
    pub model: Option<String>,
    /// The GitHub account that read `context`. The turn runs as exactly this
    /// account or is not sent.
    pub account: Option<String>,
    /// Read by the model after the prompt, on this and later turns; the
    /// conversation does not show it.
    pub context: Option<String>,
    /// What `context` holds, in words, for the line under the turn.
    pub context_label: Option<String>,
}

/// The model catalogue each account was last offered, loaded by any chat:
/// the Copilot section's Load available models fills it for the sidebar too.
#[derive(Default)]
pub(super) struct ModelCatalogue(HashMap<String, Vec<Model>>);

impl gpui_kit::Global for ModelCatalogue {}

impl ModelCatalogue {
    pub(super) fn store(cx: &mut App, account: &str, models: Vec<Model>) {
        cx.default_global::<Self>()
            .0
            .insert(account.to_ascii_lowercase(), models);
    }

    fn offers(cx: &App, account: &str, model: &str) -> Option<bool> {
        cx.try_global::<Self>()?
            .0
            .get(&account.to_ascii_lowercase())
            .map(|models| models.iter().any(|offered| offered.id == model))
    }
}

/// Reads an account's model catalogue; tests replace it.
pub(super) type Loader = Rc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<Model>, &'static str>>>;

pub(super) fn loader() -> Loader {
    Rc::new(|account| Box::pin(async move { buddy_core::copilot_models::list(&account).await }))
}

/// Starts a queued prompt's turn; tests replace it.
pub(super) type Starter =
    Rc<dyn Fn(RunOptions, &RecordOptions) -> Result<(RunHandle, BoxFuture<'static, ()>), Failure>>;

pub(super) fn starter() -> Starter {
    Rc::new(|options: RunOptions, record: &RecordOptions| {
        copilot_assistant::start_with(options, record.clone())
            .map(|(run, driver)| (run, Box::pin(driver) as BoxFuture<'static, ()>))
    })
}

enum ModelChoice {
    /// The account's catalogue is being read before the model is chosen.
    Checking,
    /// The sent model, or `None` for the Model field's.
    Chosen(Option<String>),
}

/// An injected prompt that has not started its turn: the assistant was busy,
/// its model was still being checked, or the turn could not start.
pub(super) struct Pending {
    id: u64,
    pub(super) prompt: String,
    requested: Option<String>,
    choice: ModelChoice,
    pub(super) account: Option<String>,
    pub(super) context: Option<String>,
    context_label: Option<String>,
}

impl Pending {
    /// The model the turn uses; `None` is the Model field's.
    pub(super) fn model(&self) -> Option<String> {
        match &self.choice {
            ModelChoice::Chosen(model) => model.clone(),
            ModelChoice::Checking => None,
        }
    }

    /// The line shown under the turn and under the queued prompt.
    pub(super) fn note(&self) -> String {
        let model = match (&self.choice, &self.requested) {
            (ModelChoice::Checking, Some(requested)) => format!("checking {requested}…"),
            (ModelChoice::Chosen(Some(model)), _) => model.clone(),
            _ => "the Model field's model".into(),
        };
        let mut note = format!("Model: {model}");
        if let Some(account) = &self.account {
            note.push_str(&format!(" · as {account}"));
        }
        if let Some(label) = &self.context_label {
            note.push_str(&format!(" · with {label} as context"));
        }
        note
    }
}

impl ChatView {
    /// Queue another view's prompt and send it at once if the assistant can
    /// take it. A prompt already queued is never replaced.
    pub(crate) fn inject(
        &mut self,
        prompt: AssistantPrompt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.injected.is_some() {
            self.notice = Some(
                "Another prompt is already queued. Send or discard it before sending a new one."
                    .into(),
            );
            cx.notify();
            return;
        }
        // A closed assistant has not been drawn yet: start from the account
        // and model a new conversation would show.
        self.apply_defaults(window, cx);
        let busy = self.run.as_ref().is_some_and(|run| run.snapshot().busy);
        // A conversation not yet started switches to the account that read
        // the prompt's data. One under way keeps its account; the send below
        // then refuses rather than run as another account.
        if let Some(required) = prompt.account.as_deref()
            && self.messages.is_empty()
            && self.review.is_none()
            && !busy
            && !self
                .account
                .read(cx)
                .value()
                .trim()
                .eq_ignore_ascii_case(required)
        {
            let required = required.to_string();
            self.account
                .update(cx, |state, cx| state.set_value(required, window, cx));
        }
        let requested = prompt
            .model
            .map(|model| model.trim().to_string())
            .filter(|model| !model.is_empty());
        self.inject_seq += 1;
        self.injected = Some(Pending {
            id: self.inject_seq,
            prompt: prompt.prompt,
            choice: if requested.is_some() {
                ModelChoice::Checking
            } else {
                ModelChoice::Chosen(None)
            },
            requested,
            account: prompt.account,
            context: prompt.context,
            context_label: prompt.context_label,
        });
        self.error = None;
        self.notice = None;
        self.choose_model(window, cx);
        cx.notify();
    }

    /// The account the queued prompt's turn runs as.
    fn queued_account(&self, cx: &App) -> String {
        self.injected
            .as_ref()
            .and_then(|pending| pending.account.clone())
            .unwrap_or_else(|| self.account.read(cx).value().trim().to_string())
    }

    /// Check the sent model against the account's catalogue, read once if no
    /// chat has loaded it, then send. A model the catalogue does not list,
    /// or one that cannot be checked, gives way to the Model field's.
    fn choose_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.injected else {
            return;
        };
        let (id, Some(requested)) = (pending.id, pending.requested.clone()) else {
            self.send_queued(window, cx);
            return;
        };
        if !matches!(pending.choice, ModelChoice::Checking) {
            self.send_queued(window, cx);
            return;
        }
        let account = self.queued_account(cx);
        if let Some(offered) = ModelCatalogue::offers(cx, &account, &requested) {
            self.chosen(id, Some(offered), &account, window, cx);
            return;
        }
        if account.is_empty() || !cx.has_global::<Runtime>() {
            self.chosen(id, None, &account, window, cx);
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
                this.chosen(id, offered, &account, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn chosen(
        &mut self,
        id: u64,
        offered: Option<bool>,
        account: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The prompt was discarded or sent while its catalogue loaded.
        let Some(pending) = self.injected.as_mut().filter(|pending| pending.id == id) else {
            return;
        };
        let requested = pending.requested.clone().unwrap_or_default();
        let shown = if account.is_empty() {
            "this account"
        } else {
            account
        };
        pending.choice = match offered {
            Some(true) => ModelChoice::Chosen(Some(requested)),
            Some(false) => {
                self.notice = Some(format!(
                    "{requested} is not offered to {shown}, so this prompt uses the Model field's model."
                ));
                ModelChoice::Chosen(None)
            }
            None => {
                self.notice = Some(format!(
                    "The models offered to {shown} could not be checked, so this prompt uses the Model field's model."
                ));
                ModelChoice::Chosen(None)
            }
        };
        self.send_queued(window, cx);
    }

    /// Send the queued prompt as the account that read its data, or keep it
    /// queued and say why.
    pub(super) fn send_queued(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(pending) = &self.injected else {
            return;
        };
        if matches!(pending.choice, ModelChoice::Checking) {
            return;
        }
        let shown = self.account.read(cx).value().trim().to_string();
        if let Some(required) = pending.account.clone() {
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
                self.error = Some(format!(
                    "{required} is not a configured GitHub account, so this prompt was not sent."
                ));
                cx.notify();
                return;
            }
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
        if self.injected.is_none() {
            self.notice = notice;
        } else if self.error.is_none() {
            self.notice = Some(notice.unwrap_or_else(|| {
                "The assistant is still responding. Send the queued prompt once the response finishes."
                    .into()
            }));
        } else {
            self.notice = notice;
        }
        cx.notify();
    }

    /// The queued prompt, its model and context line, and its actions.
    pub(super) fn queued_block(
        &self,
        busy: bool,
        cx: &mut Context<Self>,
    ) -> Option<gpui_kit::AnyElement> {
        let pending = self.injected.as_ref()?;
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let checking = matches!(pending.choice, ModelChoice::Checking);
        Some(
            v_flex()
                .gap_1()
                .p_2()
                .border_1()
                .border_color(border)
                .rounded_md()
                .child(div().text_color(muted).child("Queued prompt"))
                .child(div().whitespace_normal().child(pending.prompt.clone()))
                .child(div().text_sm().text_color(muted).child(pending.note()))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new("assistant-send-queued")
                                .label("Send queued prompt")
                                .primary()
                                .disabled(busy || checking)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.send_queued(window, cx)),
                                ),
                        )
                        .child(
                            Button::new("assistant-discard-queued")
                                .label("Discard")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.injected = None;
                                    this.notice = None;
                                    this.error = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }
}

#[cfg(test)]
impl ChatView {
    /// The queued prompt and the model it was sent with, if one waits.
    pub(crate) fn queued_state(&self) -> Option<(String, Option<String>)> {
        self.injected
            .as_ref()
            .map(|pending| (pending.prompt.clone(), pending.requested.clone()))
    }
}

#[cfg(test)]
#[path = "chat_inject_tests.rs"]
mod tests;
