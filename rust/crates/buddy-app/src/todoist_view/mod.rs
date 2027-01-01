//! Native Todoist planning. Service mutations require explicit user actions.
#[cfg(test)]
mod calendar_groups_tests;
mod editor;
mod tasks;
#[cfg(test)]
mod tests;
use std::{collections::HashSet, sync::Arc};

use crate::shell::sidebar;
use crate::theme::BuddyPalette;
use buddy_core::todoist::{
    Client, Id, WritePhase, credentials,
    planner::{Coverage, Dataset, Planner, ProjectCatalog, TaskChange},
};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::Icon;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, Window, div,
};

use crate::runtime::Runtime;
use crate::zoom::zpx;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Today,
    Upcoming,
    Projects,
}

enum Operation {
    Refresh,
    DayRefresh(jiff::Timestamp),
    Load(Coverage, Pane, Option<Id>),
    Submit(TaskChange),
    Retry,
    Cleanup,
    Discard,
    Recovery,
}
type ConnectionResult = Result<Option<(Planner, Option<String>)>, String>;
/// The flag keeps a confirmed completion hidden while the loaded list does
/// not yet reflect it.
type OperationResult = (Planner, Result<String, String>, bool);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum InlineAddTarget {
    /// Inline quick-add opened on the Overdue section; submits with today's due date.
    Overdue(jiff::civil::Date),
    /// Inline quick-add opened on a dated day section.
    Day(jiff::civil::Date),
}

impl InlineAddTarget {
    pub(super) fn due_date(self) -> jiff::civil::Date {
        match self {
            Self::Overdue(today) | Self::Day(today) => today,
        }
    }

    pub(super) fn button_id(self) -> String {
        match self {
            Self::Overdue(_) => "todoist-day-add-overdue".to_owned(),
            Self::Day(day) => format!("todoist-day-add-{day}"),
        }
    }

    pub(super) fn accessibility_label(self) -> String {
        match self {
            Self::Overdue(_) => "Add task for Overdue".to_owned(),
            Self::Day(day) => format!("Add task for {day}"),
        }
    }
}

pub struct TodoistView {
    pub(crate) shell_navigation: bool,
    planner: Option<Planner>,
    data: Option<Arc<Dataset>>,
    catalog: Option<Arc<ProjectCatalog>>,
    token: Entity<InputState>,
    filter: Entity<InputState>,
    pane: Pane,
    collapsed_days: HashSet<String>,
    project: Option<Id>,
    editor: Option<editor::Editor>,
    /// Inline quick-add input (`+` button on Overdue / Today / Upcoming day headers).
    inline_add: Option<(InlineAddTarget, Entity<InputState>)>,
    delete_target: Option<Id>,
    /// A task hidden from the list while its completion is in flight.
    completing: Option<Id>,
    clear_token: bool,
    initialized: bool,
    active: bool,
    /// Counts 30-second ticks so periodic task refresh runs every 60 seconds while active.
    periodic_refresh_ticks: u8,
    busy: bool,
    generation: uuid::Uuid,
    connection_form: bool,
    discard_confirm: bool,
    notice: Option<String>,
    error: Option<String>,
    day_refresh_attempted: Option<(Id, jiff::civil::Date)>,
}

impl TodoistView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let token = cx.new(|cx| InputState::new(window, cx).masked(true));
        let filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Task name, description, label or project")
        });
        for input in [&token, &filter] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| {
                cx.notify();
            })
            .detach();
        }
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(30))
                    .await;
                if this
                    .update(cx, |this, cx| this.on_refresh_tick(cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            shell_navigation: false,
            planner: None,
            data: None,
            catalog: None,
            token,
            filter,
            pane: Pane::Today,
            collapsed_days: HashSet::new(),
            project: None,
            editor: None,
            inline_add: None,
            delete_target: None,
            completing: None,
            clear_token: false,
            initialized: false,
            active: false,
            periodic_refresh_ticks: 0,
            busy: false,
            generation: uuid::Uuid::new_v4(),
            connection_form: true,
            discard_confirm: false,
            notice: None,
            error: None,
            day_refresh_attempted: None,
        }
    }

    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.active = true;
        if !self.initialized && cx.has_global::<Runtime>() {
            self.connect(None, cx);
        }
    }

    pub fn set_active(&mut self, active: bool) {
        self.active = active;
        if !active {
            self.periodic_refresh_ticks = 0;
        }
    }

    fn should_periodic_refresh(&self) -> bool {
        if !self.active
            || self.busy
            || self.editor.is_some()
            || self.inline_add.is_some()
            || self.connection_form
            || self.delete_target.is_some()
        {
            return false;
        }
        let Some(data) = &self.data else {
            return false;
        };
        if data.fixed_now.is_some() {
            return false;
        }
        self.planner
            .as_ref()
            .is_some_and(|planner| planner.pending().is_none() && !planner.recovery_blocked())
    }

    fn on_refresh_tick(&mut self, cx: &mut Context<Self>) {
        if self.check_day_rollover(cx) {
            self.periodic_refresh_ticks = 0;
            return;
        }
        if !self.active {
            self.periodic_refresh_ticks = 0;
            return;
        }
        self.periodic_refresh_ticks = self.periodic_refresh_ticks.saturating_add(1);
        if self.periodic_refresh_ticks >= 2 {
            self.periodic_refresh_ticks = 0;
            if cx.has_global::<Runtime>() && self.should_periodic_refresh() {
                self.operate(Operation::Refresh, cx);
            }
        }
    }

    pub(super) fn open_inline_add(
        &mut self,
        target: InlineAddTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.can_create() || self.editor.is_some() {
            return;
        }
        self.delete_target = None;
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Task name…"));
        cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_inline_add(target, cx);
            }
            cx.notify();
        })
        .detach();
        input.update(cx, |state, cx| state.focus(window, cx));
        self.inline_add = Some((target, input));
        cx.notify();
    }

    pub(super) fn cancel_inline_add(&mut self, cx: &mut Context<Self>) {
        self.inline_add = None;
        cx.notify();
    }

    pub(super) fn submit_inline_add(&mut self, target: InlineAddTarget, cx: &mut Context<Self>) {
        if !self.can_create() {
            return;
        }
        let Some((active_target, input)) = &self.inline_add else {
            return;
        };
        if *active_target != target {
            return;
        }
        let content = input.read(cx).value().trim().to_string();
        if content.is_empty() {
            self.error = Some("Enter a task name before adding.".into());
            cx.notify();
            return;
        }
        self.inline_add = None;
        self.error = None;
        self.operate(
            Operation::Submit(TaskChange::Create(buddy_core::todoist::CreateDraft {
                content,
                description: String::new(),
                project: None,
                priority: buddy_core::todoist::Priority::from_api(1).expect("P4"),
                due: Some(target.due_date()),
            })),
            cx,
        );
    }

    fn rollover_key_at(
        &self,
        now: jiff::Timestamp,
    ) -> Result<Option<(Id, jiff::civil::Date)>, buddy_core::todoist::Error> {
        if self.busy || self.editor.is_some() || self.inline_add.is_some() || self.connection_form {
            return Ok(None);
        }
        let Some(data) = &self.data else {
            return Ok(None);
        };
        if !data.needs_day_refresh(now)? {
            return Ok(None);
        }
        let key = (data.account.clone(), data.calendar.today_at(now)?);
        Ok((self.day_refresh_attempted.as_ref() != Some(&key)).then_some(key))
    }

    fn check_day_rollover(&mut self, cx: &mut Context<Self>) -> bool {
        if !cx.has_global::<Runtime>() || self.planner.is_none() {
            return false;
        }
        let Some(now) = self.data.as_ref().map(|data| data.now()) else {
            return false;
        };
        match self.rollover_key_at(now) {
            Ok(Some(key)) => {
                // A failed automatic read remains visible with explicit Refresh
                // instead of repeatedly contacting an offline service all day.
                self.day_refresh_attempted = Some(key);
                self.delete_target = None;
                self.operate(Operation::DayRefresh(now), cx);
                true
            }
            Ok(None) => false,
            Err(error) => {
                self.error = Some(error.to_string());
                cx.notify();
                false
            }
        }
    }

    fn forget_token(&mut self, cx: &mut Context<Self>) {
        if self.busy
            || !cx.has_global::<Runtime>()
            || self
                .planner
                .as_ref()
                .is_some_and(|planner| planner.pending().is_some() || planner.recovery_blocked())
        {
            return;
        }
        self.busy = true;
        self.error = None;
        self.notice = Some("Removing the saved Todoist token…".into());
        if let Some(planner) = &mut self.planner {
            planner.require_refresh();
        }
        let generation = self.generation;
        let rx = Runtime::global(cx).spawn(async {
            let config = buddy_core::config::config_path()
                .map_err(|_| "The configuration profile is unavailable.".to_owned())?;
            credentials::clear_if_no_pending_at(&config).map_err(|error| error.to_string())
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = false;
                this.notice = None;
                match result {
                    Ok(Ok(())) => {
                        this.data = None;
                        this.catalog = None;
                        this.planner = None;
                        this.day_refresh_attempted = None;
                        this.connection_form = true;
                        this.clear_token = true;
                        this.notice = Some(
                            "The saved Todoist token was removed. Connect again to load tasks."
                                .into(),
                        )
                    }
                    Ok(Err(error)) => this.error = Some(error),
                    Err(_) => this.error = Some(
                        "Token removal is unconfirmed. Check secure storage before reconnecting."
                            .into(),
                    ),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn connect(&mut self, entered: Option<String>, cx: &mut Context<Self>) {
        if self.busy || !cx.has_global::<Runtime>() {
            return;
        }
        if self
            .planner
            .as_ref()
            .and_then(Planner::pending)
            .is_some_and(|pending| {
                matches!(
                    pending.phase(),
                    WritePhase::Confirmed | WritePhase::Rejected
                )
            })
        {
            self.error = Some("Finish recovery cleanup before changing this connection.".into());
            cx.notify();
            return;
        }
        let expected = self.planner.as_ref().and_then(|planner| {
            planner.pending().map(|change| {
                (
                    planner.account().clone(),
                    change.request().command_id(),
                    change.request().commands().to_owned(),
                )
            })
        });
        let previous = self.planner.as_mut().map(|planner| {
            planner.require_refresh();
            (planner.account().clone(), planner.coverage().clone())
        });
        let retain_data = self.data.is_some();
        self.busy = true;
        self.initialized = true;
        self.error = None;
        self.notice = Some("Checking Todoist connection and saved recovery…".into());
        self.generation = uuid::Uuid::new_v4();
        let generation = self.generation;
        let rx = Runtime::global(cx).spawn(async move {
            let config = buddy_core::config::config_path().map_err(|_| "The configuration profile is unavailable.".to_owned())?;
            let save = entered.is_some();
            let token = match entered {
                Some(token) => token,
                None => match credentials::load_at(&config).map_err(|error| error.to_string())? {
                    Some(token) => token,
                    None => {
                        if expected.is_some() {
                            return Err("A saved change needs its original Todoist account. Enter a replacement token for that account before retrying.".to_owned());
                        }
                        if retain_data {
                            return Err("No token is saved. Loaded tasks were retained. Enter a token to check this connection again.".to_owned());
                        }
                        return Ok(None);
                    }
                },
            };
            let (client, now) = if token == "native-fixture-todoist-token" {
                let (client, now) = Client::for_desktop_fixture(&token, &config).map_err(|error| error.to_string())?;
                (client, Some(now))
            } else {
                (Client::new(&token).map_err(|error| error.to_string())?, None)
            };
            let mut planner = Planner::connect(client, config.clone(), now).await.map_err(|error| error.to_string())?;
            if let Some((account, uuid, commands)) = expected
                && (planner.account() != &account || planner.pending().is_none_or(|change| {
                    change.request().command_id() != uuid || change.request().commands() != commands
                })) {
                    return Err("The saved change belongs to the original Todoist connection. Its recovery was preserved.".to_owned());
            }
            let coverage = previous.filter(|(account, _)| account == planner.account())
                .map(|(_, coverage)| coverage).unwrap_or(Coverage::All);
            let problem = match planner.refresh_connection_scope(coverage).await {
                Ok(_) => None,
                Err(error) if !retain_data && planner.catalog().is_some()
                    && error == buddy_core::todoist::TransportError::Domain(buddy_core::todoist::Error::ReadLimit) => Some(error.to_string()),
                Err(error) => return Err(error.to_string()),
            };
            if save {
                planner.save_token(&token).map_err(|error| error.to_string())?;
            }
            Ok::<_, String>(Some((planner, problem)))
        });
        self.receive_connection(generation, rx, cx);
        cx.notify();
    }

    fn receive_connection(
        &self,
        generation: uuid::Uuid,
        rx: futures::channel::oneshot::Receiver<ConnectionResult>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if this.generation != generation { return; }
                this.busy = false;
                this.notice = None;
                match result {
                    Ok(Ok(Some((planner, problem)))) => {
                        let scope_changed = this.data.as_ref().is_some_and(|old| {
                            &old.account == planner.account() && matches!(old.coverage,Coverage::Project(_))
                                && &old.coverage != planner.coverage()
                        });
                        this.project = match planner.coverage() {
                            Coverage::Project(id) => { this.pane=Pane::Projects; Some(id.clone()) },
                            Coverage::Calendar => { this.pane=Pane::Upcoming; None },
                            Coverage::All => None,
                        };
                        if scope_changed { this.notice = Some("The previous project is unavailable. Loaded an available task scope.".into()); }
                        this.data = planner.data().cloned();
                        this.catalog = planner.catalog().cloned();
                        this.planner = Some(planner);
                        this.completing = None;
                        this.inline_add = None;
                        this.connection_form = false;
                        this.clear_token = true;
                        this.day_refresh_attempted = None;
                        this.error = problem;
                    }
                    Ok(Ok(None)) => {
                        this.planner = None;
                        this.inline_add = None;
                        this.connection_form = true;
                        this.notice = Some("Connect Todoist to load your tasks. No API token is saved for this profile.".into());
                    }
                    Ok(Err(error)) => { this.connection_form = this.data.is_none(); this.error = Some(error); }
                    Err(_) => {
                        this.connection_form = this.data.is_none();
                        this.error = Some("The connection check stopped. Recheck secure storage before continuing.".into());
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    fn operate(&mut self, operation: Operation, cx: &mut Context<Self>) {
        if self.busy || !cx.has_global::<Runtime>() {
            return;
        }
        let Some(mut planner) = self.planner.take() else {
            return;
        };
        self.busy = true;
        self.error = None;
        self.notice = Some("Working with Todoist…".into());
        self.discard_confirm = false;
        let generation = self.generation;
        let submitted = matches!(&operation, Operation::Submit(_));
        let navigation = match &operation {
            Operation::Load(_, pane, project) => Some((*pane, project.clone())),
            _ => None,
        };
        let rx = Runtime::global(cx).spawn(async move {
            let mut keep_hidden = false;
            let result = match operation {
                Operation::Refresh => planner.refresh().await.map(|_| "Tasks refreshed.".to_owned()).map_err(|error| error.to_string()),
                Operation::DayRefresh(now) => planner.refresh_day_at(now).await.map(|_| "Tasks refreshed for the new account day.".to_owned()).map_err(|error| error.to_string()),
                Operation::Load(coverage, _, _) => planner.refresh_scope(coverage).await.map(|_| "Task scope loaded.".to_owned()).map_err(|error| error.to_string()),
                Operation::Cleanup => planner.retry_cleanup().map(|_| "Recovery cleanup finished. No task change was sent.".to_owned()).map_err(|error| error.to_string()),
                Operation::Discard => planner.discard_pending().map(|_| "Saved recovery discarded. Refresh to check Todoist; the remote change may already exist.".to_owned()).map_err(|error| error.to_string()),
                Operation::Recovery => planner.check_recovery().await.map(|_| "Recovery checked. Saved changes require an explicit retry.".to_owned()).map_err(|error| error.to_string()),
                Operation::Submit(change) => write_result(&mut planner, Some(change)).await
                    .map(|(message, stale)| { keep_hidden = stale; message }),
                Operation::Retry => write_result(&mut planner, None).await.map(|(message, _)| message),
            };
            (planner, result, keep_hidden)
        });
        self.receive_operation(generation, submitted, navigation, rx, cx);
        cx.notify();
    }

    fn receive_operation(
        &self,
        generation: uuid::Uuid,
        submitted: bool,
        navigation: Option<(Pane, Option<Id>)>,
        rx: futures::channel::oneshot::Receiver<OperationResult>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if this.generation != generation { return; }
                this.busy = false;
                this.notice = None;
                match result {
                    Ok((planner, result, keep_hidden)) => {
                        // A failure restores the task beside its error. A
                        // reloaded list shows the task as Todoist has it.
                        if !keep_hidden { this.completing = None; }
                        if result.is_ok() && let Some((pane, project)) = navigation {
                            this.pane = pane;
                            this.project = project;
                            this.delete_target = None;
                        }
                        if submitted && (result.is_ok() || planner.pending().is_some()) {
                            this.editor = None;
                        }
                        this.data = planner.data().cloned();
                        this.catalog = planner.catalog().cloned();
                        this.planner = Some(planner);
                        match result { Ok(notice) => this.notice = Some(notice), Err(error) => this.error = Some(error) }
                    }
                    Err(_) => {
                        this.completing = None;
                        this.connection_form = this.data.is_none();
                        this.error = Some("The operation stopped. Its outcome may be unconfirmed. Reconnect to check saved recovery before sending another change.".into());
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }
}

/// The flag is true when Todoist confirmed the change but the loaded list was
/// not refreshed to reflect it.
async fn write_result(
    planner: &mut Planner,
    change: Option<TaskChange>,
) -> Result<(String, bool), String> {
    let report = match change {
        Some(change) => planner.submit(change).await,
        None => planner.retry().await,
    }
    .map_err(|error| error.to_string())?;
    let confirmed = report.phase == WritePhase::Confirmed;
    let message = match report.phase {
        WritePhase::Confirmed => "Todoist confirmed the change.",
        WritePhase::Rejected => {
            "Todoist rejected the change. Check the task and prepare a new change after refreshing."
        }
        _ => {
            return Err(format!(
                "The change is unconfirmed. It may already exist in Todoist. Retry the saved change to reuse its original command. {}",
                report
                    .transport_problem
                    .map(|error| error.to_string())
                    .unwrap_or_default()
            ));
        }
    };
    // A rejected change left Todoist as it was. Report it now rather than
    // after a list refresh, so a rejected completion's task returns at once;
    // the message asks for a refresh before a new change.
    let rejected = report.phase == WritePhase::Rejected;
    if let Some(problem) = report.cleanup_problem {
        if !report.acknowledgement_durable {
            return Ok((
                format!(
                    "{message} The known outcome could not be saved locally. Keep this app open and retry cleanup after restoring file access. No further service write is needed. {problem}"
                ),
                confirmed,
            ));
        }
        return Ok((
            format!("{message} {problem} Retry cleanup only; do not send the change again."),
            confirmed,
        ));
    }
    if rejected {
        return Ok((message.into(), false));
    }
    match planner.refresh().await {
        Ok(_) => Ok((message.into(), false)),
        Err(error) => Ok((
            format!("{message} The task list could not refresh. {error}"),
            confirmed,
        )),
    }
}

impl Pane {
    fn title(self) -> &'static str {
        match self {
            Self::Today => "Today",
            Self::Upcoming => "Upcoming",
            Self::Projects => "Projects",
        }
    }
}

impl TodoistView {
    fn connection_controls(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        v_flex()
            .flex_1()
            .min_h_0()
            .id("todoist-connection-scroll")
            .max_w(zpx(480.))
            .gap(zpx(10.))
            .overflow_y_scroll()
            .child(
                div()
                    .text_size(zpx(16.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Todoist connection"),
            )
            .child(div().child("Todoist API token"))
            .child(
                Input::new(&self.token)
                    .aria_label("Todoist API token")
                    .disabled(self.busy),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child("Stored in your OS credential store for this configuration profile."),
            )
            .child(
                Button::new("todoist-connect")
                    .compact()
                    .primary()
                    .label("Save and connect")
                    .disabled(self.busy || self.token.read(cx).value().is_empty())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.connect(Some(this.token.read(cx).value().to_string()), cx)
                    })),
            )
            .child(
                Button::new("todoist-recheck-connection")
                    .compact()
                    .label("Recheck saved connection")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.connect(None, cx))),
            )
            .child(
                Button::new("todoist-forget-token")
                    .compact()
                    .label("Forget saved token")
                    .disabled(
                        self.busy
                            || self.planner.as_ref().is_some_and(|planner| {
                                planner.pending().is_some() || planner.recovery_blocked()
                            }),
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.forget_token(cx))),
            )
            .into_any_element()
    }

    pub(crate) fn sidebar(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let mut tree = sidebar::tree().child(sidebar::folder("Tasks", IconName::FolderOpen, cx));
        for (index, pane) in [Pane::Today, Pane::Upcoming, Pane::Projects]
            .into_iter()
            .enumerate()
        {
            tree = tree.child(
                sidebar::row(
                    ("todoist-pane", index),
                    IconName::FileText,
                    pane.title(),
                    self.pane == pane,
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| this.select_pane(pane, cx))),
            );
        }
        sidebar::panel("Tasks", cx)
            .child(tree.min_h(zpx(64.)))
            .children(self.connection_form.then(|| {
                v_flex()
                    .min_h_0()
                    .max_h(zpx(325.))
                    .h(zpx(300.))
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .p(zpx(12.))
                    .child(self.connection_controls(cx))
            }))
            .into_any_element()
    }
}

impl Render for TodoistView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.clear_token {
            self.token
                .update(cx, |state, cx| state.set_value("", window, cx));
            self.clear_token = false;
        }
        let palette = *BuddyPalette::global(cx);
        let mut count = 0;
        let mut body = v_flex().gap_3();
        if let Some(data) = &self.data {
            body = body.child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "Account {} · {} · refreshed {} UTC",
                        data.account.as_str(),
                        data.calendar.zone_name(),
                        data.read_at.strftime("%Y-%m-%d %H:%M")
                    )),
            );
        }
        if let Some(notice) = &self.notice {
            let missing = self.planner.is_none() && !self.busy;
            let color = if missing {
                palette.accent_error
            } else {
                cx.theme().foreground
            };
            body = body.child(
                h_flex()
                    .gap(zpx(8.))
                    .px(zpx(14.))
                    .py(zpx(10.))
                    .rounded(zpx(6.))
                    .border_1()
                    .border_color(color.opacity(0.2))
                    .bg(color.opacity(0.07))
                    .text_color(color)
                    .child(Icon::new(IconName::Info).size(zpx(14.)))
                    .child(div().flex_1().whitespace_normal().child(notice.clone())),
            );
        }
        if let Some(error) = &self.error {
            body = body.child(
                div()
                    .w_full()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        if let Some(planner) = &self.planner {
            if let Some(pending) = planner.pending() {
                let acknowledged = matches!(
                    pending.phase(),
                    WritePhase::Confirmed | WritePhase::Rejected
                );
                let recovery_notice = if acknowledged && !pending.acknowledgement_durable() {
                    "The service outcome is known but could not be saved locally. Keep this app open until recovery cleanup succeeds."
                } else if acknowledged {
                    "The service outcome is known. Finish local recovery cleanup before preparing another change."
                } else {
                    "A saved change is unconfirmed. It may already exist in Todoist. An explicit retry sends the same command."
                };
                body = body
                    .child(div().whitespace_normal().child(recovery_notice))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                Button::new("todoist-retry-saved")
                                    .label(if acknowledged {
                                        "Retry cleanup"
                                    } else {
                                        "Retry saved change"
                                    })
                                    .disabled(self.busy)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.operate(
                                            if acknowledged {
                                                Operation::Cleanup
                                            } else {
                                                Operation::Retry
                                            },
                                            cx,
                                        )
                                    })),
                            )
                            .child(
                                Button::new("todoist-discard-saved")
                                    .label("Discard saved recovery")
                                    .disabled(self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.discard_confirm = true;
                                        cx.notify();
                                    })),
                            ),
                    );
                if self.discard_confirm {
                    body=body.child(div().whitespace_normal().child("The change may already exist in Todoist. Discarding removes only local recovery and does not undo the service change."))
                        .child(h_flex().flex_wrap().gap_2()
                            .child(Button::new("todoist-confirm-discard").label("Confirm discard").disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.operate(Operation::Discard,cx))))
                            .child(Button::new("todoist-keep-recovery").label("Keep recovery").disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {this.discard_confirm=false;cx.notify();}))));
                }
            } else if planner.recovery_blocked() {
                body = body.child(
                    Button::new("todoist-check-recovery")
                        .label("Check saved recovery")
                        .disabled(self.busy)
                        .on_click(
                            cx.listener(|this, _, _, cx| this.operate(Operation::Recovery, cx)),
                        ),
                );
            }
        }
        if !self.connection_form && self.editor.is_none() {
            body = body.child(self.render_task_controls(cx));
        }
        let content = if self.connection_form {
            if self.shell_navigation {
                div().into_any_element()
            } else {
                self.connection_controls(cx)
            }
        } else if self.editor.is_some() {
            self.render_editor(cx)
        } else {
            let filter = Input::new(&self.filter);
            v_flex()
                .flex_1()
                .min_h_0()
                .gap_3()
                .child(div().child("Filter tasks"))
                .child(filter)
                .child(self.render_tasks(&mut count, cx))
                .into_any_element()
        };
        let header = h_flex()
            .flex_wrap()
            .gap_3()
            .debug_selector(|| "todoist-primary-controls".into())
            .justify_between()
            .pb(zpx(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_size(zpx(22.))
                    .line_height(zpx(24.))
                    .font_weight(gpui_kit::FontWeight::EXTRA_BOLD)
                    .text_color(palette.text_heading)
                    .child(self.pane.title()),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .flex_shrink_0()
                    .gap_2()
                    .children(
                        (self.editor.is_none() && (!self.connection_form || self.data.is_none()))
                            .then(|| {
                                div()
                                    .rounded(zpx(10.))
                                    .px(zpx(10.))
                                    .py(zpx(3.))
                                    .text_size(zpx(11.))
                                    .text_color(palette.text_secondary)
                                    .bg(palette.activity_bar_hover)
                                    .child(format!("{count} tasks"))
                            }),
                    )
                    .child(
                        Button::new("todoist-refresh")
                            .compact()
                            .icon(IconName::RefreshCw)
                            .label("Refresh")
                            .tooltip("Refresh")
                            .accessibility_label("Refresh")
                            .disabled(self.busy || self.planner.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.delete_target = None;
                                this.operate(Operation::Refresh, cx);
                            })),
                    )
                    .child(
                        Button::new("todoist-new-task")
                            .compact()
                            .icon(IconName::Plus)
                            .label("New task")
                            .tooltip("New task")
                            .accessibility_label("New task")
                            .disabled(!self.can_create() || self.editor.is_some())
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.open_editor(None, window, cx)
                            })),
                    )
                    .child(
                        Button::new("todoist-connection")
                            .compact()
                            .label("Connection")
                            .selected(self.connection_form)
                            .disabled(self.busy || self.editor.is_some())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.connection_form = !this.connection_form;
                                cx.notify();
                            })),
                    ),
            );
        // Secondary controls scroll independently. Navigation and connection
        // actions stay visible, with room for a whole task in compact windows.
        let controls_height = if window.viewport_size().height < crate::zoom::scaled(cx, 720.0) {
            64.0
        } else {
            300.0
        };
        v_flex()
            .size_full()
            .min_h_0()
            .px(zpx(24.))
            .py(zpx(20.))
            .gap(zpx(16.))
            .child(header)
            .child(
                body.id("todoist-controls-scroll")
                    .debug_selector(|| "todoist-secondary-controls".into())
                    .overflow_y_scroll()
                    .max_h(zpx(controls_height))
                    .flex_shrink_0(),
            )
            .child(content)
    }
}

impl TodoistView {
    pub(crate) fn destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        cx: &gpui_kit::App,
    ) -> crate::shell::navigation::Destination {
        let pane = self.pane;
        let project = self.project.clone();
        let _ = cx;
        crate::shell::navigation::Destination {
            key: format!(
                "tasks:{}:{:?}",
                pane as usize,
                project.as_ref().map(Id::as_str)
            ),
            label: pane.title().into(),
            section: Some(crate::app::Section::Tasks),
            badge: None,
            available: std::rc::Rc::new(|_| true),
            close: std::rc::Rc::new(|_| {}),
            restore: std::rc::Rc::new(move |window, cx| {
                let _ = window;
                entity.update(cx, |view, cx| {
                    view.pane = pane;
                    view.project = project.clone();
                    cx.notify();
                });
            }),
        }
    }
}
