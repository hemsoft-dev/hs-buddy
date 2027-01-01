//! Copilot's native workspace. User execution and backend refresh are explicit.
use super::markdown;
use super::model_picker::{self, ModelPickerProps};
use super::premium_badge::{self, Badge, QuotaCache};
use super::recent::{self, Recent};
use gpui_kit::EventEmitter;
use gpui_kit::StatefulInteractiveElement as _;

use buddy_core::copilot_assistant::{self, Activity, Progress, RunHandle, RunOptions, SaveState};
use buddy_core::copilot_backend::{CopilotBackend, RecordOptions};
use buddy_core::copilot_results::Category;
use buddy_core::copilot_runs::{Context as RunContext, Phase};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{ActiveTheme, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, ClipboardItem, Context, Entity, FontWeight, InteractiveElement, IntoElement,
    ParentElement, Render, Styled, TestSupportExt as _, Window, div,
};
use std::rc::Rc;

use crate::runtime::Runtime;
use crate::settings::Settings;
use crate::zoom::zpx;

struct Message {
    user: bool,
    partial: bool,
    unconfirmed: bool,
    text: String,
    /// Read by the model after `text` on every later turn, never shown: the
    /// review threads an injected prompt carries (see [`inject`]).
    context: Option<String>,
    /// A muted line under the turn, such as which model and context it used.
    note: Option<String>,
    /// J7: the Copilot account the turn ran as. A request carries only the
    /// turns of the account it runs as.
    account: String,
}
impl Message {
    fn label(&self) -> &'static str {
        match (self.user, self.partial, self.unconfirmed) {
            (true, _, _) => "You",
            (false, true, true) => "Assistant, partial response, save unconfirmed",
            (false, true, false) => "Assistant, partial response",
            (false, false, true) => "Assistant, save unconfirmed",
            _ => "Assistant",
        }
    }
}
pub(super) enum ChatEvent {
    OpenResult(String),
    /// A saved prompt run received its result ID; open a tracked result tab
    /// without disrupting the active Chat streaming view.
    TrackResultTab {
        id: String,
        label: String,
    },
    /// The Recent rows changed (a read finished or a gone result was
    /// dropped); the Copilot sidebar lists the same rows.
    RecentChanged,
}
impl EventEmitter<ChatEvent> for ChatView {}

/// A saved Copilot run promoted to the background so the user can launch
/// additional concurrent prompt runs while earlier ones continue executing.
struct TrackedRun {
    id: uuid::Uuid,
    handle: RunHandle,
    prompt_preview: String,
    model: String,
    account: String,
    tools_badge: Option<String>,
    tab_tracked: bool,
}

fn short_preview(text: &str, max_chars: usize) -> String {
    let single: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = single.chars().take(max_chars).collect();
    if single.chars().count() > max_chars {
        out.push('…');
    }
    if out.is_empty() {
        "Saved prompt".into()
    } else {
        out
    }
}
pub(crate) struct ChatView {
    sidebar_context: Option<crate::assistant_context::AssistantContext>,
    sidebar_source: Option<gpui_kit::WeakEntity<crate::app::BuddyApp>>,
    conversation_scroll: gpui_kit::ScrollHandle,
    account: Entity<InputState>,
    model: Entity<InputState>,
    prompt: Entity<TextareaState>,
    default_account: Option<String>,
    populate: bool,
    /// New conversation: re-apply the configured account on the next render.
    reset_account: bool,
    messages: Vec<Message>,
    run: Option<RunHandle>,
    current_run_saved: bool,
    current_run_prompt_preview: String,
    current_run_model: String,
    current_run_tab_tracked: bool,
    current_run_tools_badge: Option<String>,
    /// Earlier saved runs executing or finished concurrently in the background.
    background_runs: Vec<TrackedRun>,
    generation: uuid::Uuid,
    backend: Option<CopilotBackend>,
    error: Option<String>,
    notice: Option<String>,
    models: Vec<buddy_core::copilot_models::Model>,
    models_account: String,
    models_auto_attempted_account: String,
    models_loading: bool,
    models_error: Option<String>,
    model_search: Entity<InputState>,
    review: Option<buddy_core::copilot_review::CapturedReview>,
    review_loading: bool,
    apply_review: bool,
    /// Review instructions a hand-off asked for (Electron's Re-review),
    /// applied to the prompt with the captured review.
    review_instructions: Option<String>,
    /// A discarded review's prompt is cleared on the next render: it holds
    /// the captured PR's URL, which must not go out as another account.
    clear_review_prompt: bool,
    /// Electron's prompt-box category, stored on a saved result.
    category: Category,
    recent: Recent,
    /// Electron's premium usage badge beside the account field.
    badge: Badge,
    /// A prompt another view sent that has not started a turn yet.
    injected: Option<inject::Pending>,
    /// The account the current run runs as; its answer is that account's.
    run_account: String,
    /// Numbers each injected prompt, so a late catalogue read for a prompt
    /// that was discarded meanwhile is dropped.
    inject_seq: u64,
    catalogue: inject::Loader,
    starter: inject::Starter,
    /// When enabled, interactive chat/assistant sessions use ApproveAllHandler like Electron.
    allow_tools: bool,
    /// Pending fallback model ID chosen after model discovery detects an unavailable/disabled model.
    pending_model_fallback: Option<String>,
}

#[path = "chat_inject.rs"]
mod inject;
#[path = "chat_review_prompt.rs"]
mod review_prompt;
#[path = "chat_review_since.rs"]
pub(crate) mod review_since;
pub(crate) use inject::{AssistantPrompt, InjectOutcome, ModelCatalogue, Origin};
#[cfg(test)]
pub(crate) use inject::{Loader, Starter, Submission};

/// The preamble of a chat turn without a captured review or page context.
const DEFAULT_PREAMBLE: &str =
    "Answer using the supplied conversation. Format the response as Markdown.\n";

/// The preamble of a sidebar turn whose page was loaded as another account
/// (J6): nothing of that page, not even its name.
const WITHHELD_PREAMBLE: &str = "You are Buddy Assistant, an expert AI helper embedded in HemSoft Buddy.\nThe page on screen belongs to another GitHub account, so none of it is shared here.\n\nAnswer using the supplied conversation. Format the response as Markdown.\n";

/// The assistant helper and its private state directory.
pub(super) fn assistant_paths() -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let owned = buddy_core::config::config_path()
        .ok()?
        .parent()?
        .join("native-assistant");
    Some((std::env::current_exe().ok()?, owned))
}

impl ChatView {
    fn retain_answer(&mut self, unconfirmed: bool) {
        if let Some(previous) = self.run.take() {
            let previous = previous.snapshot();
            if !previous.output.is_empty() {
                let partial = !matches!(
                    previous.phase,
                    Phase::Completed | Phase::AwaitingPersistence | Phase::PersistenceFailed
                );
                self.messages.push(Message {
                    user: false,
                    partial,
                    unconfirmed,
                    text: previous.output,
                    context: None,
                    note: None,
                    account: self.run_account.clone(),
                });
            }
        }
    }
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let account = cx.new(|cx| InputState::new(window, cx).placeholder("Enter a GitHub login"));
        let model = cx.new(|cx| InputState::new(window, cx).placeholder("Copilot model ID"));
        let model_search = cx.new(|cx| InputState::new(window, cx).placeholder("Search models…"));
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .submit_on_enter(true)
                .placeholder("Ask a question or enter a prompt")
        });
        for input in [&account, &model, &model_search] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        cx.subscribe_in(
            &prompt,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                    this.send(this.review.is_some(), window, cx);
                } else {
                    if matches!(event, InputEvent::Change) {
                        this.maybe_detect_account_from_prompt(window, cx);
                    }
                    cx.notify();
                }
            },
        )
        .detach();
        Self {
            sidebar_context: None,
            sidebar_source: None,
            conversation_scroll: gpui_kit::ScrollHandle::new(),
            account,
            model,
            prompt,
            default_account: None,
            populate: true,
            reset_account: false,
            messages: Vec::new(),
            run: None,
            current_run_saved: false,
            current_run_prompt_preview: String::new(),
            current_run_model: String::new(),
            current_run_tab_tracked: false,
            current_run_tools_badge: None,
            background_runs: Vec::new(),
            generation: uuid::Uuid::new_v4(),
            backend: CopilotBackend::new(&buddy_core::convex_data::convex_url()).ok(),
            error: None,
            notice: None,
            models: Vec::new(),
            models_account: String::new(),
            models_auto_attempted_account: String::new(),
            models_loading: false,
            models_error: None,
            model_search,
            review: None,
            review_loading: false,
            apply_review: false,
            review_instructions: None,
            clear_review_prompt: false,
            category: Category::General,
            recent: Recent::default(),
            badge: Badge::default(),
            injected: None,
            run_account: String::new(),
            inject_seq: 0,
            catalogue: inject::loader(),
            starter: inject::starter(),
            allow_tools: false,
            pending_model_fallback: None,
        }
    }

    /// Detects a configured GitHub account from `https://github.com/<org>/...` URLs in the prompt.
    fn maybe_detect_account_from_prompt(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.messages.is_empty()
            || self.review.is_some()
            || self.run.as_ref().is_some_and(|run| run.snapshot().busy)
            || !cx.has_global::<Settings>()
        {
            return;
        }
        let text = self.prompt.read(cx).value().to_string();
        let Some(detected) =
            detect_account_from_prompt(&text, &Settings::global(cx).config.github.accounts)
        else {
            return;
        };
        if !self
            .account
            .read(cx)
            .value()
            .trim()
            .eq_ignore_ascii_case(&detected)
        {
            self.account
                .update(cx, |state, cx| state.set_value(detected, window, cx));
        }
    }
    pub fn set_default_account(&mut self, account: Option<String>, cx: &mut Context<Self>) {
        self.default_account = account;
        self.populate = true;
        cx.notify();
    }
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        if active {
            self.refresh_recent(cx);
            // Electron's badge checks its cache again when it is shown.
            self.sync_badge(true, cx);
        }
        cx.notify();
    }

    pub(super) fn recent(&self) -> &Recent {
        &self.recent
    }

    /// Drops a result that is known to be gone from both Recent lists.
    pub(super) fn forget_recent(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.recent.forget(id) {
            cx.emit(ChatEvent::RecentChanged);
            cx.notify();
        }
    }

    #[cfg(test)]
    pub(super) fn recent_mut(&mut self) -> &mut Recent {
        &mut self.recent
    }

    #[cfg(test)]
    pub(crate) fn enable_sidebar_for_test(&mut self) {
        self.sidebar_context = Some(crate::assistant_context::AssistantContext::section(None));
    }

    /// Follows the account field: a configured account shows its quota from
    /// the five-minute cache, or reads it; anything else hides the badge.
    /// `recheck` reads again once the cached quota is older than five minutes.
    pub(super) fn sync_badge(&mut self, recheck: bool, cx: &mut Context<Self>) {
        if self.sidebar_context.is_some() {
            return;
        }
        let typed = self.account.read(cx).value().to_string();
        let account = premium_badge::configured(&typed, cx);
        let login = account
            .as_ref()
            .map(|account| account.username.clone())
            .unwrap_or_default();
        let same = login == self.badge.login;
        if same && (!recheck || self.badge.state == premium_badge::State::Loading) {
            return;
        }
        self.badge.login = login.clone();
        self.badge.generation += 1;
        let Some(account) = account else {
            self.badge.state = premium_badge::State::Hidden;
            cx.notify();
            return;
        };
        let now = std::time::Instant::now();
        if let Some(quota) = cx
            .try_global::<QuotaCache>()
            .and_then(|cache| cache.fresh(&login, now))
        {
            self.badge.state = premium_badge::State::Shown(quota);
            cx.notify();
            return;
        }
        self.badge.state = premium_badge::State::Loading;
        cx.notify();
        if !cx.has_global::<Runtime>() {
            return;
        }
        let generation = self.badge.generation;
        let rx = Runtime::global(cx).spawn((self.badge.fetch)(account));
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            this.update(cx, |this, cx| {
                this.badge_fetched(generation, result, std::time::Instant::now(), cx)
            })
            .ok();
        })
        .detach();
    }

    /// The quota the badge shows; Electron renders nothing in every other state.
    pub(super) fn shown_quota(&self) -> Option<premium_badge::Quota> {
        match self.badge.state {
            premium_badge::State::Shown(quota) if self.sidebar_context.is_none() => Some(quota),
            _ => None,
        }
    }

    /// A late answer for an earlier account is dropped, as Electron's is.
    pub(super) fn badge_fetched(
        &mut self,
        generation: u64,
        result: Option<Result<buddy_core::copilot_usage::PremiumQuota, String>>,
        now: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        if generation != self.badge.generation {
            return;
        }
        self.badge.state = match result {
            Some(Ok(premium)) => {
                let quota = premium_badge::Quota::from_premium(&premium);
                cx.default_global::<QuotaCache>()
                    .store(&self.badge.login, quota, now);
                premium_badge::State::Shown(quota)
            }
            _ => premium_badge::State::Failed,
        };
        cx.notify();
    }

    /// Reads the 15 newest results (the sidebar's; the prompt box lists ten)
    /// and the active count again. A request made
    /// while one is loading runs once that finishes.
    pub(super) fn refresh_recent(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_context.is_some() || !cx.has_global::<Runtime>() {
            return;
        }
        if self.recent.loading {
            self.recent.stale = true;
            return;
        }
        let Some(backend) = self.backend.clone() else {
            self.recent.unavailable = true;
            return;
        };
        let generation = self.recent.begin();
        let rx = Runtime::global(cx).spawn(recent::fetch(backend));
        cx.spawn(async move |this, cx| {
            let fetched = rx.await.ok();
            this.update(cx, |this, cx| this.recent_arrived(generation, fetched, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// The reply of the Recent read started at `generation`. An outdated
    /// reply is dropped and the lists are read again, as is a list that was
    /// asked for while this read loaded.
    pub(super) fn recent_arrived(
        &mut self,
        generation: u64,
        fetched: Option<recent::Fetched>,
        cx: &mut Context<Self>,
    ) {
        let applied = self.recent.finish(generation, fetched);
        if !applied || self.recent.stale {
            self.refresh_recent(cx);
        }
        cx.emit(ChatEvent::RecentChanged);
        cx.notify();
    }

    pub(crate) fn set_sidebar_context(
        &mut self,
        context: crate::assistant_context::AssistantContext,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_context.as_ref() != Some(&context) {
            self.sidebar_context = Some(context);
            cx.notify();
        }
    }

    pub(crate) fn set_sidebar_source(
        &mut self,
        source: gpui_kit::WeakEntity<crate::app::BuddyApp>,
    ) {
        self.sidebar_source = Some(source);
    }

    /// The conversation's account is fixed once it has turns, while a run or
    /// review is under way, and while a payload is queued, submitting or not
    /// yet reconciled (J7), so no turn can change account under it.
    fn account_locked(&self, busy: bool) -> bool {
        busy || self.models_loading
            || self.review_loading
            || self.review.is_some()
            || !self.messages.is_empty()
            || self.injected.is_some()
    }

    fn refresh_sidebar_context(&mut self, cx: &gpui_kit::App) {
        if let Some(source) = self
            .sidebar_source
            .as_ref()
            .and_then(|source| source.upgrade())
        {
            self.sidebar_context = Some(source.read(cx).assistant_context(cx));
        }
    }

    /// The one place a typed turn's request is built, and so the one place
    /// page context can enter it. J6: the sidebar's page goes in only when
    /// its data was loaded as `account`, the account the turn runs as;
    /// otherwise it is left out and the notice to show is returned.
    fn conversation_prompt(&self, text: &str, account: &str) -> (String, Option<String>) {
        let (preamble, withheld) = match (&self.review, &self.sidebar_context) {
            (Some(review), _) => (review.prompt.clone(), None),
            (None, Some(context)) => match context.preamble_for(account) {
                Ok(preamble) => (preamble, None),
                Err(notice) => (WITHHELD_PREAMBLE.to_string(), Some(notice)),
            },
            (None, None) => (DEFAULT_PREAMBLE.to_string(), None),
        };
        (
            self.history_prompt(&preamble, text, None, account),
            withheld,
        )
    }

    /// `preamble`, this conversation's turns of `account` (J7: never
    /// another account's), then the new turn and any context it carries.
    fn history_prompt(
        &self,
        preamble: &str,
        text: &str,
        context: Option<&str>,
        account: &str,
    ) -> String {
        let mut full = preamble.to_string();
        let account = account.trim();
        for message in self
            .messages
            .iter()
            .filter(|message| message.account.eq_ignore_ascii_case(account))
        {
            full.push_str(if message.user {
                "\nUser: "
            } else if message.partial {
                "\nAssistant (partial response): "
            } else {
                "\nAssistant: "
            });
            full.push_str(&message.text);
            if let Some(context) = &message.context {
                full.push_str("\n\n");
                full.push_str(context);
            }
        }
        full.push_str("\nUser: ");
        full.push_str(text);
        if let Some(context) = context {
            full.push_str("\n\n");
            full.push_str(context);
        }
        full
    }

    fn resolve_review_repo_path(&self, cx: &gpui_kit::App) -> Option<std::path::PathBuf> {
        let review = self.review.as_ref()?;
        if !cx.has_global::<Settings>() {
            return None;
        }
        let (owner, repo) = review.snapshot.context.repository.split_once('/')?;
        buddy_core::copilot_sdk::resolve_account_repo_path(
            &Settings::global(cx).config,
            &review.snapshot.account,
            Some(owner),
            repo,
        )
    }

    fn active_tool_policy(
        &self,
        cx: &gpui_kit::App,
    ) -> (buddy_core::copilot_sdk::ToolPolicy, Option<String>) {
        if self.review.is_some() {
            if self.allow_tools
                && let Some(repo_root) = self.resolve_review_repo_path(cx)
            {
                let label = format!("Scoped repo tools (read-only) · {}", repo_root.display());
                return (
                    buddy_core::copilot_sdk::ToolPolicy::ScopedRepo {
                        repo_root,
                        read_only: true,
                    },
                    Some(label),
                );
            }
            return (buddy_core::copilot_sdk::ToolPolicy::Disabled, None);
        }
        if self.allow_tools {
            (
                buddy_core::copilot_sdk::ToolPolicy::AllowAll,
                Some("Copilot SDK tools enabled".into()),
            )
        } else {
            (buddy_core::copilot_sdk::ToolPolicy::Disabled, None)
        }
    }

    fn maybe_track_current_result_tab(&mut self, cx: &mut Context<Self>) {
        if self.current_run_tab_tracked || !self.current_run_saved {
            return;
        }
        if let Some(id) = self.run.as_ref().and_then(|run| run.snapshot().result_id) {
            self.current_run_tab_tracked = true;
            let label = format!(
                "Result: {}",
                short_preview(&self.current_run_prompt_preview, 28)
            );
            cx.emit(ChatEvent::TrackResultTab { id, label });
        }
    }

    fn maybe_track_background_result_tab(&mut self, run_id: uuid::Uuid, cx: &mut Context<Self>) {
        if let Some(entry) = self
            .background_runs
            .iter_mut()
            .find(|entry| entry.id == run_id)
            && !entry.tab_tracked
            && let Some(id) = entry.handle.snapshot().result_id
        {
            entry.tab_tracked = true;
            let label = format!("Result: {}", short_preview(&entry.prompt_preview, 28));
            cx.emit(ChatEvent::TrackResultTab { id, label });
        }
    }

    fn promote_current_run_to_background(&mut self, cx: &mut Context<Self>) {
        let Some(handle) = self.run.take() else {
            return;
        };
        // The promoted run's conversation moved to `background_runs`, and the
        // concurrent foreground run starts without prior history, so drop
        // earlier transcript turns to avoid sending unanswered prompts on later follow-ups.
        self.messages.clear();
        let mut updates = handle.subscribe();
        let run_id = uuid::Uuid::new_v4();
        let mut entry = TrackedRun {
            id: run_id,
            handle,
            prompt_preview: std::mem::take(&mut self.current_run_prompt_preview),
            model: std::mem::take(&mut self.current_run_model),
            account: self.run_account.clone(),
            tools_badge: self.current_run_tools_badge.take(),
            tab_tracked: self.current_run_tab_tracked,
        };
        if !entry.tab_tracked
            && let Some(id) = entry.handle.snapshot().result_id
        {
            entry.tab_tracked = true;
            let label = format!("Result: {}", short_preview(&entry.prompt_preview, 28));
            cx.emit(ChatEvent::TrackResultTab { id, label });
        }
        let mut seen = entry.handle.activity();
        self.background_runs.insert(0, entry);
        self.current_run_saved = false;
        self.current_run_tab_tracked = false;
        cx.spawn(async move |this, cx| {
            while updates.changed().await.is_ok() {
                let alive = this
                    .update(cx, |this, cx| {
                        this.maybe_track_background_result_tab(run_id, cx);
                        let now = this
                            .background_runs
                            .iter()
                            .find(|item| item.id == run_id)
                            .map(|item| item.handle.activity());
                        let Some(now) = now else {
                            return false;
                        };
                        if now != seen {
                            seen = now;
                            this.refresh_recent(cx);
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
    }

    fn send(&mut self, saved: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (policy, _) = self.active_tool_policy(cx);
        self.send_with(
            saved,
            window,
            cx,
            move |options, record| {
                copilot_assistant::start_with_policy(options, record.clone(), policy)
            },
            Self::record_review_run,
        );
    }
    /// Electron's "Run now" counts a PR review as the run starts, before its
    /// outcome is known. A rejected or uncertain write is not replayed.
    fn record_review_run(cx: &gpui_kit::App) {
        let url = buddy_core::convex_data::convex_url();
        Runtime::global(cx).spawn_detached(async move {
            if buddy_core::stats::copilot_review_activity::record(&url)
                .await
                .is_err()
            {
                log::debug!("PR review activity was not confirmed; it will not be replayed");
            }
        });
    }
    fn send_with<F: std::future::Future<Output = ()> + Send + 'static>(
        &mut self,
        saved: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        start: impl FnOnce(
            RunOptions,
            &RecordOptions,
        ) -> Result<(RunHandle, F), buddy_core::copilot_runs::Failure>,
        record_review_run: impl FnOnce(&gpui_kit::App),
    ) {
        self.send_turn(saved, false, window, cx, start, record_review_run);
    }
    /// One turn: the message box's text, or with `queued` the injected
    /// prompt waiting above it, whose model and context apply to its turn
    /// only and which leaves the message box as it is.
    fn send_turn<F: std::future::Future<Output = ()> + Send + 'static>(
        &mut self,
        saved: bool,
        queued: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        start: impl FnOnce(
            RunOptions,
            &RecordOptions,
        ) -> Result<(RunHandle, F), buddy_core::copilot_runs::Failure>,
        record_review_run: impl FnOnce(&gpui_kit::App),
    ) {
        if (!queued && self.models_loading)
            || self.review_loading
            || (!saved && self.review.is_some())
            || !cx.has_global::<Runtime>()
        {
            return;
        }
        let current_busy_or_unconfirmed = self.run.as_ref().is_some_and(|run| {
            let state = run.snapshot();
            state.busy || state.save == SaveState::Unconfirmed
        });
        let can_launch_concurrent_saved = saved
            && !queued
            && self.review.is_none()
            && self.sidebar_context.is_none()
            && self.current_run_saved
            && self.run.as_ref().is_some_and(|run| {
                let state = run.snapshot();
                state.busy && state.save != SaveState::Unconfirmed
            });
        if current_busy_or_unconfirmed && !can_launch_concurrent_saved {
            return;
        }
        // J3: a run carrying a queued payload is never replaced before it is
        // reconciled, so no other turn can answer for it.
        if !queued
            && self
                .injected
                .as_ref()
                .is_some_and(|pending| pending.submitting)
        {
            self.notice = Some(
                "The assistant is still sending the queued prompt. Send this once it is accepted or returned."
                    .into(),
            );
            cx.notify();
            return;
        }
        let field_account = self.account.read(cx).value().trim().to_string();
        // J1/J2 (see `inject`): a queued turn is built from its frozen
        // payload and this conversation's own history only.
        let queued_turn = if queued {
            let Some(turn) = self
                .injected
                .as_ref()
                .filter(|_| !saved)
                .and_then(|pending| pending.turn(&field_account))
            else {
                return;
            };
            Some(turn)
        } else {
            None
        };
        let text = match &queued_turn {
            Some(turn) => turn.prompt.clone(),
            None => self.prompt.read(cx).value().trim().to_string(),
        };
        if text.is_empty() && self.review.is_none() {
            return;
        }
        // The account the turn runs as: a captured review's, or the field's.
        let run_account = self
            .review
            .as_ref()
            .map(|review| review.snapshot.account.clone())
            .unwrap_or(field_account);
        let (full, withheld) = if let Some(turn) = &queued_turn {
            // Never the live page context: the turn may run after the user
            // has moved to a page another account can see.
            self.retain_answer(false);
            (
                self.history_prompt(
                    DEFAULT_PREAMBLE,
                    &text,
                    turn.context.as_deref(),
                    &run_account,
                ),
                None,
            )
        } else if can_launch_concurrent_saved {
            // Launching a concurrent saved prompt preserves the earlier saved
            // run in `background_runs` without folding its incomplete stream
            // into this prompt's history.
            (format!("{DEFAULT_PREAMBLE}\nUser: {text}"), None)
        } else {
            self.refresh_sidebar_context(cx);
            self.retain_answer(false);
            let (mut prompt, withheld) = self.conversation_prompt(&text, &run_account);
            if self.review.is_some()
                && matches!(
                    self.active_tool_policy(cx).0,
                    buddy_core::copilot_sdk::ToolPolicy::ScopedRepo {
                        read_only: true,
                        ..
                    }
                )
            {
                prompt = prompt.replace(
                    buddy_core::copilot_review::NO_TOOLS_SENTENCE,
                    buddy_core::copilot_review::SCOPED_READ_TOOLS_SENTENCE,
                );
            }
            (prompt, withheld)
        };
        if full.len() > 256 * 1024 {
            self.error = Some(
                "This conversation is too large for another turn. Start a new conversation.".into(),
            );
            cx.notify();
            return;
        }
        let context = RunContext {
            account: run_account.clone(),
            model: match &queued_turn {
                Some(turn) => turn.model.clone(),
                None => self.model.read(cx).value().trim().into(),
            },
            review: self
                .review
                .as_ref()
                .map(|review| review.snapshot.context.clone()),
        };
        let Some((executable, owned_directory)) = assistant_paths() else {
            self.error = Some("The private assistant directory is unavailable.".into());
            cx.notify();
            return;
        };
        let review_run = self.review.is_some();
        // A captured review is always stored as a PR Review by the backend.
        let record = RecordOptions {
            category: (saved && !review_run).then_some(self.category),
            rerun_of: None,
        };
        let result = start(
            RunOptions {
                context,
                prompt: full,
                saved,
                review: self.review.as_ref().map(|review| review.snapshot.clone()),
                backend: self.backend.clone(),
                executable,
                owned_directory,
            },
            &record,
        );
        let (run, future) = match result {
            Ok(run) => run,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        let next_tools_badge = if queued {
            None
        } else {
            self.active_tool_policy(cx).1
        };
        if review_run {
            record_review_run(cx);
        }
        if can_launch_concurrent_saved {
            self.promote_current_run_to_background(cx);
        }
        let prompt_preview = if text.is_empty() {
            self.review
                .as_ref()
                .map(|r| format!("PR Review: {}", r.snapshot.title))
                .unwrap_or_else(|| "Review the captured pull request.".into())
        } else {
            short_preview(&text, 64)
        };
        let run_model = self.model.read(cx).value().trim().to_string();
        let mut updates = run.subscribe();
        self.run = Some(run);
        self.current_run_saved = saved;
        self.current_run_prompt_preview = prompt_preview;
        self.current_run_model = run_model;
        self.current_run_tab_tracked = false;
        self.current_run_tools_badge = next_tools_badge;
        self.run_account = run_account.clone();
        self.maybe_track_current_result_tab(cx);
        if queued {
            // J3: it stays queued until the session confirms submission.
            if let Some(pending) = &mut self.injected {
                pending.submitting = true;
            }
        } else {
            self.messages.push(Message {
                user: true,
                partial: false,
                unconfirmed: false,
                text: if text.is_empty() {
                    "Review the captured pull request.".into()
                } else {
                    text
                },
                note: None,
                context: None,
                account: run_account,
            });
        }
        self.error = None;
        // J6: say when the page on screen was left out of the request.
        self.notice = withheld;
        self.generation = uuid::Uuid::new_v4();
        if self.sidebar_context.is_some() {
            self.conversation_scroll.scroll_to_bottom();
        }
        let generation = self.generation;
        if queued && let Some(pending) = &mut self.injected {
            pending.run = Some(generation);
        }
        if !queued {
            self.prompt
                .update(cx, |prompt, cx| prompt.set_value("", window, cx));
        }
        Runtime::global(cx).spawn_detached(future);
        cx.spawn(async move |this, cx| {
            // A saved run refreshes Recent and the badge when its record is
            // created and again when it finishes.
            let mut seen = Activity::STARTED;
            while updates.changed().await.is_ok() {
                if this
                    .update(cx, |this, cx| {
                        if this.generation == generation {
                            if this.sidebar_context.is_some() {
                                this.conversation_scroll.scroll_to_bottom();
                            }
                            this.observe_injected(cx);
                            this.maybe_track_current_result_tab(cx);
                            let now = saved
                                .then(|| this.run.as_ref().map(RunHandle::activity))
                                .flatten();
                            if let Some(now) = now.filter(|now| *now != seen) {
                                seen = now;
                                this.refresh_recent(cx);
                            }
                            cx.notify();
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }
    fn new_conversation(&mut self, cx: &mut Context<Self>) {
        if self.review_loading {
            return;
        }
        if self.sidebar_context.is_some() {
            if let Some(run) = &self.run {
                run.cancel();
            }
        } else if self.run.as_ref().is_some_and(|run| {
            let state = run.snapshot();
            state.busy || state.save == SaveState::Unconfirmed
        }) {
            return;
        }
        self.run = None;
        self.current_run_saved = false;
        self.current_run_prompt_preview.clear();
        self.current_run_model.clear();
        self.current_run_tab_tracked = false;
        self.current_run_tools_badge = None;
        self.allow_tools = false;
        // The prompt box was filled from the capture with its PR's URL; a new
        // conversation may run as another account, so it starts empty.
        self.clear_review_prompt |= self.review.is_some();
        self.review = None;
        self.apply_review = false;
        self.review_instructions = None;
        self.injected = None;
        self.messages.clear();
        self.error = None;
        self.notice = None;
        self.generation = uuid::Uuid::new_v4();
        // A new conversation starts from Settings' account again; an ongoing
        // one keeps the account it started with.
        self.reset_account = true;
        self.populate = true;
        cx.notify();
    }
    /// Hydrate available models from the shared `ModelCatalogue` or auto-load
    /// them once per selected account when the IO runtime is active.
    pub(crate) fn sync_models_for_account(&mut self, cx: &mut Context<Self>) {
        // An injected prompt manages its own frozen model check (J1/J4) and
        // must neither spawn a duplicate catalogue read nor rewrite `self.model`.
        if self.injected.is_some() {
            return;
        }
        let account = self.account.read(cx).value().trim().to_string();
        if account.is_empty() || self.models_account.eq_ignore_ascii_case(&account) {
            return;
        }
        if let Some(cached) = ModelCatalogue::get(cx, &account) {
            let current = self.model.read(cx).value().trim().to_string();
            let current_ok = !current.is_empty()
                && cached
                    .iter()
                    .any(|m| !m.is_disabled && m.id.eq_ignore_ascii_case(&current));
            if !current_ok && let Some(fallback) = cached.iter().find(|m| !m.is_disabled) {
                self.pending_model_fallback = Some(fallback.id.clone());
            }
            self.models = cached;
            self.models_account = account.clone();
            self.models_auto_attempted_account = account;
            self.models_error = None;
            return;
        }
        let is_known_account = self
            .review
            .as_ref()
            .is_some_and(|r| r.snapshot.account.eq_ignore_ascii_case(&account))
            || self
                .default_account
                .as_deref()
                .is_some_and(|d| d.eq_ignore_ascii_case(&account))
            || (cx.has_global::<Settings>()
                && Settings::global(cx)
                    .config
                    .github
                    .accounts
                    .iter()
                    .any(|a| a.username.eq_ignore_ascii_case(&account)));
        if !is_known_account
            || self.models_loading
            || self
                .models_auto_attempted_account
                .eq_ignore_ascii_case(&account)
            || !cx
                .try_global::<Runtime>()
                .is_some_and(Runtime::has_io_reactor)
        {
            return;
        }
        self.models_auto_attempted_account = account;
        self.load_models_internal(false, cx);
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        self.load_models_internal(true, cx);
    }

    fn load_models_internal(&mut self, manual: bool, cx: &mut Context<Self>) {
        if self.models_loading
            || !cx.has_global::<Runtime>()
            || self.run.as_ref().is_some_and(|run| run.snapshot().busy)
        {
            return;
        }
        let account = self.account.read(cx).value().trim().to_string();
        if account.is_empty() {
            let msg = "Choose a GitHub account before loading models.".to_string();
            self.models_error = Some(msg.clone());
            if manual {
                self.error = Some(msg);
            }
            cx.notify();
            return;
        }
        self.models_loading = true;
        self.models_error = None;
        self.models_auto_attempted_account = account.clone();
        if manual {
            self.error = None;
        }
        let rx = Runtime::global(cx).spawn((self.catalogue)(account.clone()));
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                this.models_loading = false;
                // Every chat checks an injected prompt's model against it.
                if let Ok(Ok(models)) = &result {
                    inject::ModelCatalogue::store(cx, &account, models.clone());
                }
                if this
                    .account
                    .read(cx)
                    .value()
                    .trim()
                    .eq_ignore_ascii_case(&account)
                {
                    match result {
                        Ok(Ok(models)) => {
                            let current = this.model.read(cx).value().trim().to_string();
                            let current_ok = !current.is_empty()
                                && models
                                    .iter()
                                    .any(|m| !m.is_disabled && m.id.eq_ignore_ascii_case(&current));
                            if !current_ok
                                && let Some(fallback) = models.iter().find(|m| !m.is_disabled)
                            {
                                this.pending_model_fallback = Some(fallback.id.clone());
                            }
                            this.models = models;
                            this.models_account = account;
                            this.models_error = None;
                        }
                        Ok(Err(error)) => {
                            this.models_error = Some(error.into());
                            if manual {
                                this.error = Some(error.into());
                            }
                        }
                        Err(_) => {
                            let msg = "Model discovery stopped. Try loading models again.";
                            this.models_error = Some(msg.into());
                            if manual {
                                this.error = Some(msg.into());
                            }
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}

impl ChatView {
    /// The PR's review capture. A re-review also reads the changes since
    /// its reviewed head and fills the review instructions with Electron's
    /// prompt once the capture succeeds; a refused or failed capture drops it.
    pub(super) fn prepare_review_with(
        &mut self,
        client: buddy_core::github::GitHubClient,
        pull: buddy_core::github::PullRef,
        re_review: Option<review_since::ReReview>,
        cx: &mut Context<Self>,
    ) {
        if self.models_loading
            || self.review_loading
            || !self.messages.is_empty()
            || self.run.is_some()
            || self.review.is_some()
        {
            self.error=Some("Start a new conversation before preparing another PR review. Your existing conversation is retained.".into());
            cx.notify();
            return;
        }
        // Invariant D1: a review capture never discards or repurposes text
        // the user typed. Any capture from GitHub (Review with Buddy
        // assistant…, Request AI Review, Re-review) is refused while the
        // prompt holds a draft; the prompt cannot be edited while a capture
        // runs, and the capture's instructions never replace a draft.
        if !self.prompt.read(cx).value().trim().is_empty() {
            self.error = Some(
                "Send or clear your draft before preparing a PR review. Your draft is retained."
                    .into(),
            );
            cx.notify();
            return;
        }
        if !cx.has_global::<Runtime>() {
            return;
        }
        self.review_loading = true;
        self.error = None;
        let rx = Runtime::global(cx).spawn(async move {
            let review = buddy_core::copilot_review::capture(&client, &pull).await?;
            Ok::<_, &'static str>(match re_review {
                Some(re_review) => {
                    let scoped = review_since::scope(&client, &pull, review, &re_review).await;
                    (scoped.review, Some(scoped.instructions), scoped.notice)
                }
                None => (review, None, None),
            })
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                this.review_loading = false;
                match result {
                    Ok(Ok((review, instructions, notice))) => {
                        this.review = Some(review);
                        this.apply_review = true;
                        this.allow_tools = false;
                        this.review_instructions = instructions;
                        if notice.is_some() {
                            this.notice = notice;
                        }
                    }
                    Ok(Err(error)) => this.error = Some(error.into()),
                    Err(_) => {
                        this.error = Some(
                            "PR review preparation stopped. Return to the PR and try again.".into(),
                        )
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
}
impl ChatView {
    /// The account and model a new conversation starts from, applied when it
    /// is first drawn or, for an injected prompt, before it is sent.
    fn apply_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.populate {
            return;
        }
        if self.reset_account || self.account.read(cx).value().is_empty() {
            // Electron's prompt box starts from Settings > Copilot SDK's
            // account, and falls back to the active gh login when unset.
            let configured = Settings::global(cx).config.copilot.gh_account.trim();
            let account = if configured.is_empty() {
                self.default_account.clone()
            } else {
                Some(configured.to_string())
            };
            // A new conversation with nothing to fall back to (the active
            // login is still unknown) starts empty rather than keeping the
            // previous account; a later login lookup then fills it.
            if let Some(account) = account.or_else(|| self.reset_account.then(String::new)) {
                self.account
                    .update(cx, |state, cx| state.set_value(account, window, cx));
            }
        }
        if self.model.read(cx).value().is_empty() {
            let model = Settings::global(cx).config.copilot.model.clone();
            self.model
                .update(cx, |state, cx| state.set_value(model, window, cx));
        }
        self.populate = false;
        self.reset_account = false;
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if std::mem::take(&mut self.clear_review_prompt) {
            self.prompt
                .update(cx, |state, cx| state.set_value(String::new(), window, cx));
        }
        if self.apply_review {
            if let Some(review) = &self.review {
                self.account.update(cx, |state, cx| {
                    state.set_value(review.snapshot.account.clone(), window, cx)
                });
                // D1: a capture never discards a draft typed while it loaded.
                // An empty prompt opens on Electron's Re-review instructions,
                // or else on the default review prompt as Electron's panel does.
                let instructions = self.review_instructions.take();
                if !self.prompt.read(cx).value().trim().is_empty() {
                    self.notice =
                        Some("Your draft was kept; the review prompt was not filled in.".into());
                } else if let Some(instructions) = instructions {
                    self.prompt
                        .update(cx, |state, cx| state.set_value(instructions, window, cx));
                } else {
                    self.reset_review_prompt(window, cx);
                }
            }
            self.apply_review = false;
        }
        self.apply_defaults(window, cx);
        self.sync_models_for_account(cx);
        if let Some(fallback) = self.pending_model_fallback.take() {
            self.model
                .update(cx, |state, cx| state.set_value(fallback, window, cx));
        }
        self.sync_badge(false, cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let border = theme.border;
        let danger = theme.danger;
        let is_sidebar = self.sidebar_context.is_some();
        let snapshot = self.run.as_ref().map(RunHandle::snapshot);
        let busy = snapshot.as_ref().is_some_and(|state| state.busy);
        let can_cancel = snapshot.as_ref().is_some_and(|state| {
            state.busy
                && matches!(
                    state.phase,
                    Phase::AwaitingRecord | Phase::Prepared | Phase::Sending | Phase::Streaming
                )
        });
        let uncertain = snapshot
            .as_ref()
            .is_some_and(|state| state.save == SaveState::Unconfirmed);
        let empty = self.review.is_none() && self.prompt.read(cx).value().trim().is_empty();

        let current_account = self.account.read(cx).value().trim().to_string();
        let current_model = self.model.read(cx).value().trim().to_string();
        let active_models = if self.models_account.eq_ignore_ascii_case(&current_account) {
            self.models.clone()
        } else {
            Vec::new()
        };
        let view_for_select = cx.entity().downgrade();
        let view_for_refresh = cx.entity().downgrade();
        let model_picker = model_picker::render_model_picker(ModelPickerProps {
            id_prefix: if is_sidebar {
                "assistant-model-picker"
            } else {
                "copilot-model-picker"
            },
            current: current_model,
            models: active_models,
            search: self.model_search.clone(),
            loading: self.models_loading,
            disabled: busy || self.review_loading,
            compact: is_sidebar,
            error: self.models_error.clone(),
            on_select: Rc::new(move |id, window, cx| {
                let _ = view_for_select.update(cx, |this, cx| {
                    this.model
                        .update(cx, |state, cx| state.set_value(id, window, cx));
                    cx.notify();
                });
            }),
            on_refresh: Rc::new(move |_, cx| {
                let _ = view_for_refresh.update(cx, |this, cx| {
                    this.load_models(cx);
                });
            }),
        });
        // The category row and Recent sit below the prompt; the conversation
        // keeps room for the exchange and its status line however much they take.
        let mut body = v_flex()
            .id("copilot-conversation")
            .track_scroll(&self.conversation_scroll)
            .flex_1()
            .min_h(zpx(160.0))
            .gap_4()
            .overflow_y_scroll();
        if self.messages.is_empty() && self.sidebar_context.is_none() {
            body = body.child(div().text_color(muted).child(
                "Ask a question, run a saved prompt, or review a pull request from GitHub.",
            ));
        }
        if self.messages.is_empty()
            && let Some(context) = &self.sidebar_context
        {
            body = body.child(
                div()
                    .text_color(muted)
                    .child("Ask me anything about what you're viewing, or about Buddy itself."),
            );
            for (index, suggestion) in context.suggestions().iter().enumerate() {
                let prompt = suggestion.to_string();
                body = body.child(
                    Button::new(("assistant-suggestion", index))
                        .label(prompt.clone())
                        .disabled(busy)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.prompt.update(cx, |state, cx| {
                                state.set_value(prompt.clone(), window, cx)
                            });
                            this.send(false, window, cx);
                        })),
                );
            }
        }
        for (index, message) in self.messages.iter().enumerate() {
            body = body.child(
                v_flex()
                    .gap_1()
                    .child(div().text_color(muted).child(message.label()))
                    .child(markdown::response(
                        ("copilot-message", index),
                        message.text.clone(),
                    ))
                    .children(
                        message
                            .note
                            .clone()
                            .map(|note| div().text_sm().text_color(muted).child(note)),
                    ),
            );
        }
        if let Some(state) = &snapshot {
            let label = match state.progress {
                Progress::Preparing => "Preparing assistant…",
                Progress::Running => "Assistant is responding…",
                Progress::Stopping => "Stopping assistant…",
                Progress::Finished => "Assistant",
            };
            let mut answer = v_flex().gap_2().child(div().text_color(muted).child(label));
            if !state.output.is_empty() {
                answer = answer.child(markdown::response(
                    "copilot-live-answer",
                    state.output.clone(),
                ));
            }
            if state.phase == Phase::Cancelled {
                answer = answer.child(
                    div()
                        .text_color(muted)
                        .child("Cancelled. Partial output is retained."),
                );
            }
            if let Some(error) = state.failure
                && state.save != SaveState::Reconciled
            {
                answer = answer.child(div().text_color(danger).child(error.to_string()));
            }
            if state.cleanup_warning {
                answer = answer.child(
                    div()
                        .text_color(danger)
                        .child("Assistant cleanup could not be confirmed."),
                );
            }
            if state.save == SaveState::Saved {
                answer = answer.child(div().text_color(muted).child("Saved to results."));
            }
            if state.save == SaveState::Saving {
                answer = answer.child(div().text_color(muted).child("Saving result…"));
            }
            if uncertain {
                answer = answer.child(
                    Button::new("copilot-retry-save")
                        .label(if state.result_id.is_some() {
                            "Retry saving result"
                        } else {
                            "Reconcile saved request"
                        })
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(future) = this.run.as_ref().and_then(RunHandle::retry_save)
                            {
                                Runtime::global(cx).spawn_detached(future);
                                cx.notify();
                            }
                        })),
                );
            }
            if state.save == SaveState::Reconciled {
                answer = answer.child(div().text_color(muted).child("Saved request checked."));
            }
            if !state.busy
                && matches!(state.save, SaveState::Saved | SaveState::Reconciled)
                && let Some(id) = &state.result_id
            {
                let id = id.clone();
                answer = answer.child(
                    Button::new("copilot-open-saved-result")
                        .label("Inspect saved result")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(ChatEvent::OpenResult(id.clone()))
                        })),
                );
            }
            if uncertain && !state.busy {
                answer=answer.child(Button::new("copilot-keep-answer-continue").label(if state.output.is_empty(){"Continue conversation"}else{"Keep answer and continue"}).on_click(cx.listener(|this,_,_,cx|{
                this.retain_answer(true);this.notice=Some("Conversation kept locally. Check saved results to confirm storage.".into());cx.notify();
            })));
            }
            if !state.output.is_empty() {
                answer = answer.child(
                    Button::new("copilot-copy-answer")
                        .label("Copy answer")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(run) = &this.run {
                                cx.write_to_clipboard(ClipboardItem::new_string(
                                    run.snapshot().output,
                                ));
                                this.notice = Some("Answer copied.".into());
                                cx.notify();
                            }
                        })),
                );
            }
            body = body.child(answer);
        }
        if !self.background_runs.is_empty() && !is_sidebar {
            let mut panel = v_flex()
                .id("copilot-concurrent-runs")
                .role(gpui_kit::Role::Region)
                .aria_label("Background runs")
                .test_support()
                .gap_2()
                .p_2()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(border)
                .bg(theme.secondary)
                .child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(muted)
                        .child(format!("Background runs ({})", self.background_runs.len())),
                );
            for (idx, entry) in self.background_runs.iter().enumerate() {
                let snap = entry.handle.snapshot();
                let bg_unconfirmed = snap.save == SaveState::Unconfirmed;
                let status_text = if bg_unconfirmed {
                    "Save unconfirmed"
                } else {
                    match (snap.progress, snap.phase) {
                        (Progress::Preparing, _) => "Preparing",
                        (Progress::Running, _) => "Running",
                        (Progress::Stopping, _) => "Stopping",
                        (Progress::Finished, Phase::Completed) => "Completed",
                        (Progress::Finished, Phase::Cancelled) => "Cancelled",
                        (Progress::Finished, _) => "Failed",
                    }
                };
                let status_color = if bg_unconfirmed {
                    theme.warning
                } else {
                    match (snap.progress, snap.phase) {
                        (Progress::Preparing | Progress::Running | Progress::Stopping, _) => {
                            theme.info
                        }
                        (Progress::Finished, Phase::Completed) => theme.success,
                        (Progress::Finished, Phase::Cancelled) => theme.warning,
                        (Progress::Finished, _) => danger,
                    }
                };
                let entry_id = entry.id;
                let result_id = snap.result_id.clone();
                let has_output = !snap.output.is_empty();
                let can_stop =
                    snap.busy && matches!(snap.progress, Progress::Preparing | Progress::Running);
                let mut row = h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(
                                div()
                                    .px_1()
                                    .rounded(zpx(4.0))
                                    .bg(status_color.opacity(0.16))
                                    .text_xs()
                                    .text_color(status_color)
                                    .child(status_text),
                            )
                            .child(div().text_xs().child(entry.prompt_preview.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child(format!("{} · @{}", entry.model, entry.account)),
                            )
                            .children(entry.tools_badge.clone().map(|badge| {
                                div()
                                    .px_1()
                                    .rounded(zpx(4.0))
                                    .bg(theme.warning.opacity(0.16))
                                    .text_xs()
                                    .text_color(theme.warning)
                                    .child(badge)
                            })),
                    );
                let mut btns = h_flex().gap_1();
                if bg_unconfirmed && !snap.busy {
                    btns = btns.child(
                        Button::new(("copilot-bg-retry-save", idx))
                            .xsmall()
                            .label(if result_id.is_some() {
                                "Retry save"
                            } else {
                                "Reconcile"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(future) = this
                                    .background_runs
                                    .iter()
                                    .find(|r| r.id == entry_id)
                                    .and_then(|r| r.handle.retry_save())
                                {
                                    Runtime::global(cx).spawn_detached(future);
                                    cx.notify();
                                }
                            })),
                    );
                }
                if !snap.busy && has_output {
                    btns = btns.child(
                        Button::new(("copilot-bg-copy", idx))
                            .xsmall()
                            .label("Copy answer")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(item) =
                                    this.background_runs.iter().find(|r| r.id == entry_id)
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        item.handle.snapshot().output,
                                    ));
                                    this.notice = Some("Answer copied.".into());
                                    cx.notify();
                                }
                            })),
                    );
                }
                if let Some(res_id) = result_id {
                    btns = btns.child(
                        Button::new(("copilot-bg-open", idx))
                            .xsmall()
                            .label("Open result")
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ChatEvent::OpenResult(res_id.clone()));
                            })),
                    );
                }
                if can_stop {
                    btns = btns.child(
                        Button::new(("copilot-bg-cancel", idx))
                            .xsmall()
                            .label("Cancel")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if let Some(item) =
                                    this.background_runs.iter().find(|r| r.id == entry_id)
                                {
                                    item.handle.cancel();
                                    cx.notify();
                                }
                            })),
                    );
                } else if !snap.busy {
                    btns = btns.child(
                        Button::new(("copilot-bg-dismiss", idx))
                            .xsmall()
                            .ghost()
                            .label(if bg_unconfirmed { "Discard" } else { "Dismiss" })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.background_runs.retain(|r| r.id != entry_id);
                                cx.notify();
                            })),
                    );
                }
                row = row.child(btns);
                panel = panel.child(row);
            }
            body = body.child(panel);
        }
        let configured_accounts: Vec<(String, String)> = if cx.has_global::<Settings>() {
            Settings::global(cx)
                .config
                .github
                .accounts
                .iter()
                .filter(|a| !a.username.is_empty())
                .map(|a| (a.username.clone(), a.org.clone()))
                .collect()
        } else {
            Vec::new()
        };
        let account_locked = self.account_locked(busy);
        let account_dropdown = (!configured_accounts.is_empty()).then(|| {
            let accounts = configured_accounts.clone();
            let current = current_account.clone();
            let view = cx.entity().downgrade();
            let label = if current.is_empty() {
                "Account ▾".to_string()
            } else {
                format!("@{current} ▾")
            };
            let mut btn = Button::new("copilot-account-picker")
                .outline()
                .icon(Icon::new(IconName::User).size(zpx(12.0)))
                .label(label)
                .tooltip("GitHub account for Copilot")
                .disabled(account_locked);
            btn = if is_sidebar {
                btn.xsmall()
            } else {
                btn.small()
            };
            btn.dropdown_menu(move |mut menu, _, _| {
                for (user, org) in &accounts {
                    let u = user.clone();
                    let label = if org.is_empty() {
                        format!("@{u}")
                    } else {
                        format!("@{u} ({org})")
                    };
                    let view = view.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(current.eq_ignore_ascii_case(&u))
                            .on_click(move |_, window, cx| {
                                let u = u.clone();
                                let _ = view.update(cx, |this, cx| {
                                    this.account
                                        .update(cx, |state, cx| state.set_value(u, window, cx));
                                    this.models_auto_attempted_account.clear();
                                    this.load_models(cx);
                                });
                            }),
                    );
                }
                menu
            })
        });

        let header = if is_sidebar {
            v_flex()
                .gap_2()
                .pb_2()
                .border_b_1()
                .border_color(border)
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Sparkles)
                                        .size(zpx(15.0))
                                        .text_color(theme.primary),
                                )
                                .child(
                                    div()
                                        .text_size(zpx(14.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Copilot Assistant"),
                                )
                                .children(
                                    self.header_badge().map(|badge| {
                                        div().text_xs().text_color(muted).child(badge)
                                    }),
                                ),
                        )
                        .child(
                            Button::new("copilot-new-conversation")
                                .xsmall()
                                .label("Clear")
                                .on_click(cx.listener(|this, _, _, cx| this.new_conversation(cx))),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_1()
                        .children(account_dropdown)
                        .child(model_picker),
                )
        } else {
            v_flex()
                .gap_2()
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(div().text_lg().child("Conversation"))
                                .children(
                                    self.header_badge().map(|badge| {
                                        div().text_sm().text_color(muted).child(badge)
                                    }),
                                ),
                        )
                        .child(
                            Button::new("copilot-new-conversation")
                                .label("New conversation")
                                .disabled(busy || uncertain || self.review_loading)
                                .on_click(cx.listener(|this, _, _, cx| this.new_conversation(cx))),
                        ),
                )
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_end()
                        .gap_3()
                        .child(
                            v_flex()
                                .gap_1()
                                .w(zpx(200.0))
                                .child("GitHub account")
                                .child(Input::new(&self.account).disabled(account_locked)),
                        )
                        .children(account_dropdown)
                        .children(self.shown_quota().map(|quota| {
                            v_flex()
                                .justify_end()
                                .child(premium_badge::render(quota, cx))
                        }))
                        .child(v_flex().gap_1().child("Model").child(model_picker)),
                )
        };

        let allow_concurrent_save =
            !is_sidebar && self.review.is_none() && self.current_run_saved && !uncertain;
        let prompt_disabled = (busy && !allow_concurrent_save) || self.review_loading;
        let review_repo_scope = self.resolve_review_repo_path(cx);
        let review_tools_checked =
            self.review.is_some() && self.allow_tools && review_repo_scope.is_some();
        let warning = theme.warning;
        let tools_control = if !is_sidebar {
            Some(if let Some(review) = &self.review {
                let repo_name = review
                    .snapshot
                    .context
                    .repository
                    .split_once('/')
                    .map(|(_, repo)| repo.to_string())
                    .unwrap_or_else(|| review.snapshot.context.repository.clone());
                let mut row = h_flex().flex_wrap().items_center().gap_2().child(
                    Checkbox::new("copilot-allow-tools")
                        .label(format!("Allow read-only repo tools ({repo_name})"))
                        .checked(review_tools_checked)
                        .disabled(busy || review_repo_scope.is_none())
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.allow_tools = *checked;
                            cx.notify();
                        })),
                );
                if let Some(path) = &review_repo_scope {
                    if review_tools_checked {
                        row = row.child(
                            div()
                                .id("copilot-tools-active-badge")
                                .role(gpui_kit::Role::Status)
                                .aria_label(format!(
                                    "Scoped repo tools enabled (read-only) for {}",
                                    path.display()
                                ))
                                .test_support()
                                .max_w_full()
                                .whitespace_normal()
                                .px_2()
                                .py(zpx(2.0))
                                .rounded(zpx(4.0))
                                .bg(warning.opacity(0.18))
                                .border_1()
                                .border_color(warning.opacity(0.5))
                                .text_xs()
                                .text_color(warning)
                                .child(format!(
                                    "Scoped repo tools enabled (read-only) · {}",
                                    path.display()
                                )),
                        );
                    }
                } else {
                    row = row.child(div().text_xs().text_color(muted).child(
                        "Configure a local repo root in Settings → Accounts to enable read-only repo tools.",
                    ));
                }
                row
            } else {
                let mut row = h_flex().flex_wrap().items_center().gap_2().child(
                    Checkbox::new("copilot-allow-tools")
                        .label("Allow Copilot SDK tools (approveAll)")
                        .checked(self.allow_tools)
                        .disabled(busy && !allow_concurrent_save)
                        .on_click(cx.listener(|this, checked: &bool, _, cx| {
                            this.allow_tools = *checked;
                            cx.notify();
                        })),
                );
                if self.allow_tools {
                    row = row.child(
                        div()
                            .id("copilot-tools-active-badge")
                            .role(gpui_kit::Role::Status)
                            .aria_label("Copilot SDK tools enabled")
                            .test_support()
                            .px_2()
                            .py(zpx(2.0))
                            .rounded(zpx(4.0))
                            .bg(warning.opacity(0.18))
                            .border_1()
                            .border_color(warning.opacity(0.5))
                            .text_xs()
                            .text_color(warning)
                            .child("Copilot SDK tools enabled"),
                    );
                }
                row
            })
        } else {
            None
        };

        let mut content = v_flex()
            .size_full()
            .gap_2()
            .child(header)
            .child(body)
            .children(self.sidebar_context.as_ref().map(|context| {
                div()
                    .px_2()
                    .py_1()
                    .rounded(zpx(4.0))
                    .bg(theme.secondary)
                    .border_1()
                    .border_color(border)
                    .text_xs()
                    .text_color(muted)
                    .child(context.summary.clone())
            }))
            .children(self.queued_block(busy, cx))
            .children((!is_sidebar).then(|| {
                div().text_color(muted).child(if self.review.is_some() {
                    "Review prompt"
                } else {
                    "Message"
                })
            }))
            .child(
                div()
                    .capture_key_down(cx.listener(
                        |this, event: &gpui_kit::KeyDownEvent, window, cx| {
                            let accel = if cfg!(target_os = "macos") {
                                event.keystroke.modifiers.platform
                            } else {
                                event.keystroke.modifiers.control
                            };
                            if accel && event.keystroke.key == "enter" {
                                cx.stop_propagation();
                                this.send(true, window, cx);
                            }
                        },
                    ))
                    .h(zpx(if is_sidebar { 58.0 } else { 72.0 }))
                    .child(Textarea::new(&self.prompt).disabled(prompt_disabled)),
            )
            .children(self.review_prompt_actions(busy, cx))
            .children((!is_sidebar).then(|| {
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().text_color(muted).child(if self.review.is_some() {
                        "Enter or Ctrl+Enter runs and saves this review · Shift+Enter adds a newline"
                    } else {
                        "Enter sends · Ctrl+Enter runs and saves · Shift+Enter adds a newline"
                    }))
                    .children(tools_control)
            }))
            .children((!is_sidebar).then(|| {
                self.category_picker(
                    (busy && !allow_concurrent_save) || self.models_loading || self.review_loading,
                    cx,
                )
            }))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child({
                                let mut send_btn = Button::new("copilot-send")
                                    .label(if is_sidebar { "Send" } else { "Send message" })
                                    .primary()
                                    .disabled(
                                        busy || self.models_loading
                                            || self.review_loading
                                            || self.review.is_some()
                                            || uncertain
                                            || empty,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send(false, window, cx)
                                    }));
                                if is_sidebar {
                                    send_btn = send_btn.small();
                                }
                                send_btn
                            })
                            .children((!is_sidebar).then(|| {
                                Button::new("copilot-run-save")
                                    .label("Run and save")
                                    .disabled(
                                        (busy && !allow_concurrent_save)
                                            || self.models_loading
                                            || self.review_loading
                                            || uncertain
                                            || empty,
                                    )
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.send(true, window, cx)
                                    }))
                            }))
                            .child({
                                let mut cancel_btn = Button::new("copilot-cancel")
                                    .label(if is_sidebar { "Stop" } else { "Cancel response" })
                                    .disabled(!can_cancel)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some(run) = &this.run {
                                            run.cancel();
                                        }
                                        cx.notify();
                                    }));
                                if is_sidebar {
                                    cancel_btn = cancel_btn.small();
                                }
                                cancel_btn
                            }),
                    )
                    .children(is_sidebar.then(|| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Enter to send · Shift+Enter newline")
                    })),
            )
            .border_color(border);
        if self.review_loading {
            content = content.child(
                div()
                    .text_color(muted)
                    .child("Capturing the PR head, file patches and review threads…"),
            );
        }
        if let Some(review) = &self.review {
            content=content.child(div().text_color(muted).child(format!("Reviewing {} #{} at {} as {}. Run and save stores the captured review; it does not post to GitHub. The PR may advance after capture.",review.snapshot.context.repository,review.snapshot.context.pull_request,review.snapshot.context.head,review.snapshot.account)));
        }
        if let Some(error) = &self.error {
            content = content.child(div().text_color(danger).child(error.clone()));
        }
        if let Some(notice) = &self.notice {
            content = content.child(div().text_color(muted).child(notice.clone()));
        }
        // Recent helps start or pick up a prompt; during a conversation the
        // conversation keeps the space. New conversation brings Recent back.
        if self.sidebar_context.is_none() && self.messages.is_empty() {
            content = content.child(self.recent_list(cx));
        }
        content
    }
}

impl ChatView {
    /// Electron's prompt-header "N active" badge; the sidebar assistant has none.
    fn local_active_saved_runs(&self) -> usize {
        let current = usize::from(
            self.current_run_saved && self.run.as_ref().is_some_and(|run| run.snapshot().busy),
        );
        let bg = self
            .background_runs
            .iter()
            .filter(|entry| entry.handle.snapshot().busy)
            .count();
        current + bg
    }

    fn header_badge(&self) -> Option<String> {
        if self.sidebar_context.is_some() {
            return None;
        }
        let local = self.local_active_saved_runs();
        let backend_badge = self.recent.badge();
        if local == 0 {
            return backend_badge;
        }
        let backend_count = backend_badge
            .as_deref()
            .and_then(|s| s.split_whitespace().next())
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
        Some(format!("{} active", local.max(backend_count)))
    }

    /// Electron's category dropdown beside Send. A captured review is always
    /// a PR Review.
    fn category_picker(&self, disabled: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let chosen = if self.review.is_some() {
            Category::PrReview
        } else {
            self.category
        };
        let mut row = h_flex().flex_wrap().items_center().gap_2().child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child("Category"),
        );
        for (index, category) in Category::ALL.into_iter().enumerate() {
            row = row.child(
                Button::new(("copilot-category", index))
                    .label(category.label())
                    .selected(chosen == category)
                    .disabled(disabled || self.review.is_some())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.category = category;
                        cx.notify();
                    })),
            );
        }
        row
    }

    /// Electron's "Recent" list; a row opens it. Refresh is always offered.
    fn recent_list(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let muted = cx.theme().muted_foreground;
        let mut list = v_flex()
            .id("copilot-recent-list")
            .gap_1()
            // About three rows; the list scrolls for the rest of the ten.
            .max_h(zpx(108.0))
            .overflow_y_scroll();
        let now = recent::now_ms();
        for (index, row) in self.recent.prompt_rows().enumerate() {
            let id = row.id.clone();
            list = list.child(
                Button::new(("copilot-recent-row", index))
                    .label(recent::line(row, now))
                    .ghost()
                    .w_full()
                    .tooltip(row.prompt_preview.clone())
                    .on_click(
                        cx.listener(move |_, _, _, cx| cx.emit(ChatEvent::OpenResult(id.clone()))),
                    ),
            );
        }
        let header = h_flex()
            .gap_2()
            .items_center()
            .child(div().text_color(muted).child("Recent"))
            .child(
                Button::new("copilot-recent-refresh")
                    .label(if self.recent.loading {
                        "Refreshing…"
                    } else {
                        "Refresh"
                    })
                    .ghost()
                    .disabled(self.recent.loading)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_recent(cx))),
            );
        let mut section = v_flex().gap_1();
        // The header carries Refresh, so it stays even when nothing is saved yet.
        section = section.child(header);
        if self.recent.unavailable {
            section = section.child(
                div()
                    .text_color(muted)
                    .child("Recent results could not be refreshed."),
            );
        }
        if !self.recent.rows.is_empty() {
            section = section.child(list);
        }
        if self.recent.partial {
            section = section.child(div().text_color(muted).child(
                "Some recent results were too large to list here. Saved results has them all.",
            ));
        }
        section.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    #[gpui_kit::test]
    fn enter_attempts_send_without_inserting_a_newline_and_shift_enter_edits(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        let prompt = cx.update(|cx| view.read(cx).prompt.clone());
        cx.update_window(handle, |_, window, cx| {
            window.click(("input", prompt.entity_id()), cx);
            window.input("synthetic message", cx);
            window.press("enter", cx);
        })
        .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            let view = view.read(cx);
            assert_eq!(prompt.read(cx).value(), "synthetic message");
            assert!(view.error.is_some());
            assert!(view.run.is_none());
            assert!(view.messages.is_empty());
        });
        cx.update_window(handle, |_, window, cx| window.press("shift-enter", cx))
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(prompt.read(cx).value(), "synthetic message\n"));
    }
}

#[cfg(test)]
mod review_stats_tests {
    use super::*;
    use buddy_core::copilot_backend::ReviewSnapshot;
    use buddy_core::copilot_results::summaries::ThreadStats;
    use buddy_core::copilot_runs::{Failure, ReviewContext};
    use std::cell::Cell;
    use std::rc::Rc;

    fn captured() -> buddy_core::copilot_review::CapturedReview {
        buddy_core::copilot_review::CapturedReview {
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

    /// A real handle whose driver never runs, so the run stays busy like a
    /// review in progress. Nothing is started or written.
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
    fn a_pr_review_counts_once_when_its_run_starts_and_nothing_else_counts(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        let temp = tempfile::tempdir().unwrap();
        let counted = Rc::new(Cell::new(0));
        let send = |cx: &mut gpui_kit::TestAppContext, saved: bool, fail: bool| {
            let counted = counted.clone();
            let temp = &temp;
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.send_with(
                        saved,
                        window,
                        cx,
                        |options, record| {
                            assert!(options.saved);
                            // A captured review is stored as a PR Review by the backend.
                            assert_eq!(record.category.is_some(), options.review.is_none());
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
        cx.update(|cx| view.update(cx, |view, _| view.review = Some(captured())));
        // A run that cannot start never reaches the point Electron counts.
        send(cx, true, true);
        assert_eq!(counted.get(), 0);
        send(cx, true, false);
        assert_eq!(counted.get(), 1);
        // The review is still running, so another attempt is refused uncounted.
        send(cx, true, false);
        assert_eq!(counted.get(), 1);
        cx.update(|cx| view.update(cx, |view, _| assert!(view.run.is_some())));
        // A saved prompt without a captured PR is not a review run.
        cx.update(|cx| {
            view.update(cx, |view, _| {
                view.run = None;
                view.review = None;
            })
        });
        let prompt = cx.update(|cx| view.read(cx).prompt.clone());
        cx.update_window(handle, |_, window, cx| {
            prompt.update(cx, |prompt, cx| {
                prompt.set_value("Synthetic prompt", window, cx)
            })
        })
        .unwrap();
        send(cx, true, false);
        assert_eq!(counted.get(), 1);
        cx.update(|cx| view.update(cx, |view, _| assert!(view.run.is_some())));
    }

    #[gpui_kit::test]
    fn a_review_capture_never_discards_a_draft(cx: &mut gpui_kit::TestAppContext) {
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        let pull = buddy_core::github::PullRef::new(
            buddy_core::github::RepositoryRef::parse("owner/repo").unwrap(),
            7,
        )
        .unwrap();
        let client = buddy_core::github::GitHubClients::configured()
            .for_account(buddy_core::github::AccountScope::new("synthetic", "owner").unwrap());
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.prompt.update(cx, |prompt, cx| {
                    prompt.set_value("My unsent draft", window, cx)
                });
                // D1: Re-review and the plain capture are both refused.
                for re_review in [
                    Some(review_since::ReReview {
                        reviewed_head: Some("a".repeat(40)),
                    }),
                    None,
                ] {
                    view.error = None;
                    view.prepare_review_with(client.clone(), pull.clone(), re_review, cx);
                    assert!(!view.review_loading, "D1: no capture started");
                    assert!(
                        view.error
                            .as_deref()
                            .unwrap()
                            .contains("Send or clear your draft")
                    );
                    assert_eq!(view.prompt.read(cx).value().as_ref(), "My unsent draft");
                }
                // D1: instructions arriving for a prompt that holds text keep it.
                view.review = Some(captured());
                view.apply_review = true;
                view.review_instructions = Some("Scoped re-review".into());
                drop(view.render(window, cx));
                assert_eq!(view.prompt.read(cx).value().as_ref(), "My unsent draft");
                assert!(view.notice.as_deref().unwrap().contains("draft was kept"));
            })
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_re_review_fills_the_captured_reviews_instructions_once(cx: &mut gpui_kit::TestAppContext) {
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                // What a successful capture leaves for the next frame.
                view.review = Some(captured());
                view.apply_review = true;
                view.review_instructions = Some("Scoped re-review".into());
                drop(view.render(window, cx));
                assert_eq!(view.prompt.read(cx).value().as_ref(), "Scoped re-review");
                assert_eq!(view.account.read(cx).value().as_ref(), "synthetic-account");
                assert!(view.review_instructions.is_none());
                // A typed edit is kept: the instructions apply once.
                view.prompt
                    .update(cx, |prompt, cx| prompt.set_value("Edited", window, cx));
                drop(view.render(window, cx));
                assert_eq!(view.prompt.read(cx).value().as_ref(), "Edited");
                // A new conversation drops instructions never applied.
                view.review_instructions = Some("Unapplied".into());
                view.new_conversation(cx);
                assert!(view.review_instructions.is_none());
            })
        })
        .unwrap();
    }
}

#[cfg(test)]
mod sidebar_tests {
    use super::*;
    use gpui_kit::test::TestWindowExt as _;
    #[gpui_kit::test]
    fn sidebar_clear_cancels_pending_turn_and_preserves_current_context(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let (window, sidebar) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = ChatView::new(window, cx);
                        view.set_sidebar_context(
                            crate::assistant_context::AssistantContext::section(None),
                            cx,
                        );
                        view
                    })
                })
            }))
            .unwrap();
        cx.run_until_parked();
        cx.update(|cx| {
            sidebar.update(cx, |view, cx| {
                view.messages.push(Message {
                    user: true,
                    partial: false,
                    unconfirmed: false,
                    text: "Previous question".into(),
                    context: None,
                    note: None,
                    account: "fixture-account".into(),
                });
                view.set_sidebar_context(
                    crate::assistant_context::AssistantContext {
                        summary: "Pull Request #823 in hemsoft-dev/hs-buddy".into(),
                        kind: "pr-detail",
                        details: "Visible synthetic PR description".into(),
                        account: Some("fixture-account".into()),
                        multi_account: false,
                    },
                    cx,
                );
                let (prompt, withheld) =
                    view.conversation_prompt("Summarize this PR", "fixture-account");
                assert!(withheld.is_none());
                assert!(prompt.contains("#823 in hemsoft-dev/hs-buddy"));
                assert!(prompt.contains("Visible synthetic PR description"));
                assert!(prompt.contains("User: Previous question"));
                assert!(prompt.ends_with("User: Summarize this PR"));
                assert!(!prompt.contains("Dashboard screen"));
            })
        });
        let temp = tempfile::tempdir().unwrap();
        let (run, future) = buddy_core::copilot_assistant::start(RunOptions {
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
        .unwrap();
        let observer = run.subscribe();
        cx.update(|cx| {
            sidebar.update(cx, |view, cx| {
                view.run = Some(run);
                cx.notify();
            })
        });
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            window.click("copilot-new-conversation", cx)
        })
        .unwrap();
        cx.run_until_parked();
        tokio::runtime::Runtime::new().unwrap().block_on(future);
        assert!(observer.has_changed().unwrap_or(true));
        assert!(!temp.path().join("must-remain-absent").exists());
        cx.update(|cx| {
            let view = sidebar.read(cx);
            assert!(view.messages.is_empty());
            assert!(view.run.is_none());
            assert!(
                !view
                    .conversation_prompt("New question", "")
                    .0
                    .contains("Previous question")
            );
            assert!(
                view.sidebar_context
                    .as_ref()
                    .unwrap()
                    .summary
                    .contains("#823")
            );
        });
    }
}

#[cfg(test)]
mod account_tests {
    use super::*;

    fn chat(cx: &mut gpui_kit::TestAppContext, saved_account: &str) -> Entity<ChatView> {
        let (window, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let mut config = buddy_core::config::AppConfig::default();
                config.copilot.gh_account = saved_account.into();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        view.update(&mut visual, |view, cx| {
            view.set_default_account(Some("cli-login".into()), cx)
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
        view
    }

    /// Electron's `CopilotPromptBox` starts from Settings' `copilot.ghAccount`.
    #[gpui_kit::test]
    fn a_new_chat_starts_from_the_settings_account(cx: &mut gpui_kit::TestAppContext) {
        let view = chat(cx, "chosen-account");
        cx.update(|cx| {
            assert_eq!(view.read(cx).account.read(cx).value(), "chosen-account");
        });
    }

    /// Saving another account in Settings applies to the next conversation,
    /// not to the one already under way.
    #[gpui_kit::test]
    fn a_new_conversation_picks_up_a_newly_saved_account(cx: &mut gpui_kit::TestAppContext) {
        let view = chat(cx, "first-account");
        cx.update(|cx| {
            let mut config = Settings::global(cx).config.clone();
            config.copilot.gh_account = "second-account".into();
            cx.set_global(Settings::new(config));
            view.update(cx, |view, cx| {
                view.set_default_account(Some("cli-login".into()), cx)
            });
        });
        let window = cx.update(|cx| cx.windows()[0]);
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|cx| assert_eq!(view.read(cx).account.read(cx).value(), "first-account"));
        view.update(&mut visual, |view, cx| view.new_conversation(cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|cx| assert_eq!(view.read(cx).account.read(cx).value(), "second-account"));
    }

    /// A new conversation without a saved account or a known login starts
    /// empty, and the login fills it once the lookup resolves.
    #[gpui_kit::test]
    fn a_new_conversation_without_a_known_login_does_not_keep_the_previous_account(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let view = chat(cx, "first-account");
        cx.update(|cx| {
            let mut config = Settings::global(cx).config.clone();
            config.copilot.gh_account = String::new();
            cx.set_global(Settings::new(config));
            view.update(cx, |view, cx| view.set_default_account(None, cx));
        });
        let window = cx.update(|cx| cx.windows()[0]);
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        view.update(&mut visual, |view, cx| view.new_conversation(cx));
        visual.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|cx| assert_eq!(view.read(cx).account.read(cx).value(), ""));
        view.update(&mut visual, |view, cx| {
            view.set_default_account(Some("later-login".into()), cx)
        });
        visual.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|cx| assert_eq!(view.read(cx).account.read(cx).value(), "later-login"));
    }

    /// With no saved account, the active `gh` login fills the field.
    #[gpui_kit::test]
    fn a_new_chat_falls_back_to_the_active_cli_login(cx: &mut gpui_kit::TestAppContext) {
        let view = chat(cx, "");
        cx.update(|cx| {
            assert_eq!(view.read(cx).account.read(cx).value(), "cli-login");
        });
    }

    #[test]
    fn detects_configured_account_from_github_url_in_prompt() {
        let accounts = vec![
            buddy_core::config::GitHubAccount {
                username: "hemsoft".into(),
                org: "hemsoft-dev".into(),
                repo_root: None,
                usage_provider: None,
                extra: Default::default(),
            },
            buddy_core::config::GitHubAccount {
                username: "workuser".into(),
                org: "ReliasLearning".into(),
                repo_root: None,
                usage_provider: None,
                extra: Default::default(),
            },
        ];
        assert_eq!(
            detect_account_from_prompt(
                "Please inspect https://github.com/reliaslearning/my-repo/pull/42",
                &accounts
            ),
            Some("workuser".into())
        );
        assert_eq!(detect_account_from_prompt("No links here", &accounts), None);
    }

    #[gpui_kit::test]
    fn concurrent_saved_runs_promote_earlier_run_to_background_and_update_active_badge(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        let temp = tempfile::tempdir().unwrap();
        let config = buddy_core::config::AppConfig::default();
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config.clone()));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();

        let idle_run = |options: RunOptions, temp: &tempfile::TempDir| {
            copilot_assistant::start(RunOptions {
                context: options.context,
                prompt: options.prompt,
                saved: false,
                review: None,
                backend: None,
                executable: temp.path().join("never-start.exe"),
                owned_directory: temp.path().join("must-remain-absent"),
            })
            .map(|(run, _)| (run, std::future::ready(())))
        };

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.account
                    .update(cx, |state, cx| state.set_value("alice", window, cx));
                view.model
                    .update(cx, |state, cx| state.set_value("gpt-4.1", window, cx));
                view.prompt.update(cx, |state, cx| {
                    state.set_value("First concurrent prompt", window, cx)
                });
                view.allow_tools = true;
                view.send_with(true, window, cx, |opts, _| idle_run(opts, &temp), |_| {});
                assert_eq!(view.background_runs.len(), 0);
                assert_eq!(view.header_badge().as_deref(), Some("1 active"));
                assert_eq!(
                    view.current_run_tools_badge.as_deref(),
                    Some("Copilot SDK tools enabled")
                );

                // Toggle tools OFF and launch a second saved run while the first saved run is still busy.
                // Promoted background run must retain its own tools badge while the new run has None.
                view.allow_tools = false;
                view.prompt.update(cx, |state, cx| {
                    state.set_value("Second concurrent prompt", window, cx)
                });
                view.send_with(true, window, cx, |opts, _| idle_run(opts, &temp), |_| {});
                assert_eq!(view.background_runs.len(), 1);
                assert_eq!(
                    view.background_runs[0].tools_badge.as_deref(),
                    Some("Copilot SDK tools enabled")
                );
                assert_eq!(view.current_run_tools_badge, None);
                assert_eq!(view.header_badge().as_deref(), Some("2 active"));
            });
            window.render_frame(cx);
            assert!(window.try_find("copilot-concurrent-runs").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn pr_review_tool_policy_defaults_disabled_and_scopes_to_repo_when_opted_in(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;

        let base = tempfile::tempdir().unwrap();
        let repo_dir = base.path().join("hs-buddy");
        std::fs::create_dir(&repo_dir).unwrap();
        let canonical_repo = std::fs::canonicalize(&repo_dir).unwrap();

        let mut config = buddy_core::config::AppConfig::default();
        config.github.accounts = vec![buddy_core::config::GitHubAccount {
            username: "HemSoft".into(),
            org: "hemsoft-dev".into(),
            repo_root: Some(base.path().to_string_lossy().into_owned()),
            usage_provider: None,
            extra: Default::default(),
        }];
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config.clone()));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.review = Some(buddy_core::copilot_review::CapturedReview {
                    snapshot: buddy_core::copilot_backend::ReviewSnapshot {
                        account: "HemSoft".into(),
                        context: buddy_core::copilot_runs::ReviewContext {
                            repository: "hemsoft-dev/hs-buddy".into(),
                            pull_request: 1156,
                            head: "a".repeat(40),
                        },
                        title: "Scoped tools".into(),
                        threads: buddy_core::copilot_results::summaries::ThreadStats {
                            total: 0,
                            unresolved: 0,
                            outdated: 0,
                        },
                    },
                    prompt: "PR diff".into(),
                });
                assert_eq!(
                    view.active_tool_policy(cx).0,
                    buddy_core::copilot_sdk::ToolPolicy::Disabled
                );
                view.allow_tools = true;
                assert_eq!(
                    view.active_tool_policy(cx).0,
                    buddy_core::copilot_sdk::ToolPolicy::ScopedRepo {
                        repo_root: canonical_repo,
                        read_only: true,
                    }
                );
                cx.notify();
            });
            window.render_frame(cx);
            assert!(window.try_find("copilot-allow-tools").is_some());
            assert!(window.try_find("copilot-tools-active-badge").is_some());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn follow_up_run_and_save_after_completion_keeps_conversation_history(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let config = buddy_core::config::AppConfig::default();
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config.clone()));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();

        let captured_prompts = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.account
                    .update(cx, |state, cx| state.set_value("alice", window, cx));
                view.model
                    .update(cx, |state, cx| state.set_value("gpt-4.1", window, cx));
                view.prompt
                    .update(cx, |state, cx| state.set_value("First turn", window, cx));
                let prompts = captured_prompts.clone();
                view.send_with(
                    true,
                    window,
                    cx,
                    |opts, _| {
                        prompts.borrow_mut().push(opts.prompt.clone());
                        let (run, _) = copilot_assistant::start(RunOptions {
                            context: opts.context,
                            prompt: opts.prompt,
                            saved: false,
                            review: None,
                            backend: None,
                            executable: temp.path().join("never-start.exe"),
                            owned_directory: temp.path().join("must-remain-absent"),
                        })?;
                        // Finish the first saved run before sending a follow-up.
                        run.cancel();
                        Ok((run, std::future::ready(())))
                    },
                    |_| {},
                );
                // Wait until cancelled run is no longer busy by replacing with a finished state via run.cancel()
                assert_eq!(view.background_runs.len(), 0);
            });
        })
        .unwrap();
        // Verify that once `current_run_saved` is true but `run` is finished (or None),
        // follow-up Run and save includes prior messages in conversation_prompt.
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.run = None;
                view.messages.push(Message {
                    user: false,
                    partial: false,
                    unconfirmed: false,
                    text: "First answer".into(),
                    note: None,
                    context: None,
                    account: "alice".into(),
                });
                view.prompt.update(cx, |state, cx| {
                    state.set_value("Follow-up question", window, cx)
                });
                let prompts = captured_prompts.clone();
                view.send_with(
                    true,
                    window,
                    cx,
                    |opts, _| {
                        prompts.borrow_mut().push(opts.prompt.clone());
                        copilot_assistant::start(RunOptions {
                            context: opts.context,
                            prompt: opts.prompt,
                            saved: false,
                            review: None,
                            backend: None,
                            executable: temp.path().join("never-start.exe"),
                            owned_directory: temp.path().join("must-remain-absent"),
                        })
                        .map(|(run, _)| (run, std::future::ready(())))
                    },
                    |_| {},
                );
                assert_eq!(view.background_runs.len(), 0);
            });
        })
        .unwrap();
        let prompts = captured_prompts.borrow();
        assert_eq!(prompts.len(), 2);
        assert!(prompts[1].contains("User: First turn"));
        assert!(prompts[1].contains("Assistant: First answer"));
        assert!(prompts[1].contains("User: Follow-up question"));
    }

    #[gpui_kit::test]
    fn followup_after_concurrent_launch_omits_promoted_unanswered_prompt(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let config = buddy_core::config::AppConfig::default();
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config.clone()));
                cx.set_global(Runtime::for_test(cx.background_executor().clone()));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();
        let captured_prompts = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let make_run = |opts: RunOptions| {
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            let (run, _) = copilot_assistant::start(RunOptions {
                context: opts.context,
                prompt: opts.prompt,
                saved: false,
                review: None,
                backend: None,
                executable: temp.path().join("never-start.exe"),
                owned_directory: temp.path().join("must-remain-absent"),
            })
            .unwrap();
            let _keep = tx;
            (run, async move {
                let _ = rx.await;
            })
        };
        cx.update_window(handle, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.account
                    .update(cx, |state, cx| state.set_value("alice", window, cx));
                view.model
                    .update(cx, |state, cx| state.set_value("gpt-5", window, cx));
                // Launch prompt A (stays busy while we launch prompt B concurrently).
                view.prompt
                    .update(cx, |state, cx| state.set_value("Prompt A", window, cx));
                let prompts = captured_prompts.clone();
                view.send_with(
                    true,
                    window,
                    cx,
                    |opts, _| {
                        prompts.borrow_mut().push(opts.prompt.clone());
                        Ok(make_run(opts))
                    },
                    |_| {},
                );
                // Launch prompt B concurrently while A is busy.
                view.prompt
                    .update(cx, |state, cx| state.set_value("Prompt B", window, cx));
                let prompts = captured_prompts.clone();
                view.send_with(
                    true,
                    window,
                    cx,
                    |opts, _| {
                        prompts.borrow_mut().push(opts.prompt.clone());
                        Ok(make_run(opts))
                    },
                    |_| {},
                );
                assert_eq!(view.background_runs.len(), 1);
                assert_eq!(view.messages.len(), 1);
                assert_eq!(view.messages[0].text, "Prompt B");
                // Finish B and send a follow-up; Prompt A must not leak into history.
                view.run = None;
                view.messages.push(Message {
                    user: false,
                    partial: false,
                    unconfirmed: false,
                    text: "Answer B".into(),
                    note: None,
                    context: None,
                    account: "alice".into(),
                });
                view.prompt
                    .update(cx, |state, cx| state.set_value("Follow-up C", window, cx));
                let prompts = captured_prompts.clone();
                view.send_with(
                    true,
                    window,
                    cx,
                    |opts, _| {
                        prompts.borrow_mut().push(opts.prompt.clone());
                        Ok(make_run(opts))
                    },
                    |_| {},
                );
            });
        })
        .unwrap();
        let prompts = captured_prompts.borrow();
        assert_eq!(prompts.len(), 3);
        assert!(!prompts[2].contains("Prompt A"));
        assert!(prompts[2].contains("User: Prompt B"));
        assert!(prompts[2].contains("Assistant: Answer B"));
        assert!(prompts[2].contains("User: Follow-up C"));
    }
}

/// Extracts the first `https://github.com/<org>/...` or `http://github.com/<org>/...`
/// segment from `text` and maps it to a configured account.
pub(super) fn detect_account_from_prompt(
    text: &str,
    accounts: &[buddy_core::config::GitHubAccount],
) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let mut offset = 0usize;
    while let Some(rel) = lower[offset..].find("github.com/") {
        let pos = offset + rel;
        let prefix = &lower[..pos];
        let valid_host = prefix.ends_with("https://")
            || prefix.ends_with("http://")
            || prefix.ends_with("https://www.")
            || prefix.ends_with("http://www.")
            || prefix.is_empty()
            || prefix
                .chars()
                .next_back()
                .is_some_and(|c| c.is_whitespace() || matches!(c, '(' | '[' | '<' | '"' | '\''));
        let rest_start = pos + "github.com/".len();
        if valid_host {
            let org = lower[rest_start..]
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
                .next()
                .unwrap_or("");
            if !org.is_empty()
                && let Some(account) = accounts
                    .iter()
                    .find(|a| !a.username.is_empty() && a.org.eq_ignore_ascii_case(org))
            {
                return Some(account.username.clone());
            }
        }
        offset = rest_start;
    }
    None
}

#[cfg(test)]
#[path = "premium_badge_tests.rs"]
mod premium_badge_tests;
#[cfg(test)]
#[path = "chat_prompt_tests.rs"]
mod prompt_tests;
#[cfg(test)]
#[path = "chat_review_prompt_tests.rs"]
mod review_prompt_tests;
