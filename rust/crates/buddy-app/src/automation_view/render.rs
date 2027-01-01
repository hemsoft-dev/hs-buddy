//! Jobs, schedules and run history. Recovery states lock editing until resolved.
use buddy_core::automation::{
    cron::{CronFrequency, describe_cron},
    engine::Phase,
    models::{Job, MissedPolicy, Run, Schedule, Shell, WorkerType, schedule_time},
};
use gpui_kit::assets::IconName;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::select::Select;
use gpui_kit::component::tab::{Tab, TabBar};
use gpui_kit::{AnyElement, App, SharedString, TestSupportExt as _};

use super::*;

/// Preview length for long run outputs before the user clicks "Show full output".
const OUTPUT_LIMIT: usize = 16 * 1024;

/// Minute options offered by the Cron Builder dropdown (all `00..59` minutes).
pub(super) fn cron_minute_options(frequency: CronFrequency) -> Vec<u8> {
    match frequency {
        CronFrequency::Hourly
        | CronFrequency::Daily
        | CronFrequency::Weekly
        | CronFrequency::Monthly => (0u8..60).collect(),
        CronFrequency::Minute | CronFrequency::Custom => Vec::new(),
    }
}

pub(super) fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "Dispatcher idle",
        Phase::Claiming => "Claiming a queued run",
        Phase::Running => "Running a claimed job",
        Phase::Reconciling => "Reporting a finished run",
        Phase::Attention => "Dispatcher needs attention",
    }
}

pub(super) fn status_label(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Pending => "Queued",
        RunStatus::Running => "Running",
        RunStatus::Completed => "Completed",
        RunStatus::Failed => "Failed",
        RunStatus::Cancelled => "Cancelled",
    }
}

pub(super) fn worker_label(worker: WorkerType) -> &'static str {
    match worker {
        WorkerType::Exec => "Shell command",
        WorkerType::Ai => "AI prompt",
        WorkerType::Skill => "Skill",
    }
}

pub(super) fn policy_label(policy: MissedPolicy) -> &'static str {
    match policy {
        MissedPolicy::Skip => "Skip missed runs",
        MissedPolicy::Last => "Run the latest missed",
        MissedPolicy::Catchup => "Run every missed",
    }
}

fn shell_label(shell: Shell) -> &'static str {
    match shell {
        Shell::Powershell => "PowerShell",
        Shell::Bash => "Bash",
        Shell::Cmd => "Command Prompt",
    }
}

/// Convex stores milliseconds since the epoch; show local wall time.
pub(super) fn local_time(milliseconds: f64) -> String {
    jiff::Timestamp::from_millisecond(milliseconds as i64)
        .map(|time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| "Unknown time".into())
}

/// The last `OUTPUT_LIMIT` bytes, cut on a character boundary.
pub(super) fn bounded_output(text: &str) -> (String, bool) {
    if text.len() <= OUTPUT_LIMIT {
        return (text.to_owned(), false);
    }
    let mut start = text.len() - OUTPUT_LIMIT;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    (text[start..].to_owned(), true)
}

/// Standard output first, then standard error under its own heading.
pub(super) fn combined_output(stdout: &str, stderr: &str) -> String {
    match (stdout.is_empty(), stderr.is_empty()) {
        (_, true) => stdout.to_owned(),
        (true, false) => format!(
            "Standard error:
{stderr}"
        ),
        (false, false) => format!(
            "{stdout}

Standard error:
{stderr}"
        ),
    }
}

/// Live `(stdout, stderr)` belongs to the run whose permit started the worker.
pub(super) fn live_output(
    run: Option<String>,
    output: Option<(String, String)>,
) -> Option<(String, String)> {
    run.zip(output)
        .map(|(run, (stdout, stderr))| (run, combined_output(&stdout, &stderr)))
}

/// Command workers store `{stdout, stderr, …}`; other workers store text or JSON.
pub(super) fn run_output(run: &Run) -> Option<String> {
    run.output.as_ref().map(|value| match value {
        Value::String(text) => text.clone(),
        Value::Null => String::new(),
        Value::Object(fields)
            if fields.get("stdout").is_some_and(Value::is_string)
                || fields.get("stderr").is_some_and(Value::is_string) =>
        {
            let text = |key| fields.get(key).and_then(Value::as_str).unwrap_or("");
            combined_output(text("stdout"), text("stderr"))
        }
        other => serde_json::to_string_pretty(other).unwrap_or_default(),
    })
}

/// One line describing what a job does.
pub(super) fn job_summary(job: &Job) -> String {
    let text = match job.worker_type {
        WorkerType::Exec => job.config.command.clone().unwrap_or_default(),
        WorkerType::Ai => job.config.prompt.clone().unwrap_or_default(),
        WorkerType::Skill => match &job.config.action {
            Some(action) => format!(
                "{} · {action}",
                job.config.skill_name.as_deref().unwrap_or("")
            ),
            None => job.config.skill_name.clone().unwrap_or_default(),
        },
    };
    let line = text.lines().next().unwrap_or("").trim();
    let mut summary: String = line.chars().take(120).collect();
    if line.chars().count() > 120 || text.lines().nth(1).is_some() {
        summary.push('…');
    }
    summary
}

impl AutomationView {
    fn job_name<'a>(&'a self, id: &str) -> &'a str {
        self.snapshot
            .jobs
            .iter()
            .find(|job| job.id == id)
            .map(|job| job.name.as_str())
            .unwrap_or("Deleted job")
    }

    /// An old result does not belong above a new editor.
    fn dismiss_notice(&mut self) {
        self.snapshot.notice = None;
        if let Some(handle) = &self.handle {
            handle.send(Command::DismissNotice);
        }
    }

    pub(super) fn schedule_name(&self, id: &str) -> Option<&str> {
        self.snapshot
            .schedules
            .iter()
            .find(|schedule| schedule.id == id)
            .map(|schedule| schedule.name.as_str())
    }

    pub(super) fn open_job(
        &mut self,
        job: Option<Job>,
        duplicate: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form::new_job(job.as_ref(), duplicate, window, cx);
        let load_ai = form.worker == WorkerType::Ai;
        let account = form.ai_account.clone();
        self.form = Some(form);
        self.cleanup_confirm = false;
        self.dismiss_notice();
        self.error = None;
        if load_ai && self.ai_models.is_empty() && !self.ai_models_loading {
            self.refresh_ai_models(account, cx);
        }
        cx.notify();
    }

    fn open_schedule(
        &mut self,
        schedule: Option<Schedule>,
        job_id: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let jobs = self.snapshot.jobs.clone();
        self.form = Some(Form::new_schedule(
            schedule.as_ref(),
            job_id,
            &jobs,
            window,
            cx,
        ));
        self.cleanup_confirm = false;
        self.dismiss_notice();
        self.error = None;
        cx.notify();
    }

    fn commands(&self, cx: &mut Context<Self>) -> gpui_kit::Div {
        let editing = self.form.is_some();
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(
                Button::new("automation-refresh")
                    .compact()
                    .icon(IconName::RefreshCw)
                    .accessibility_label("Refresh")
                    .tooltip("Refresh")
                    .disabled(self.busy || self.handle.is_none())
                    .on_click(
                        cx.listener(|this, _, _, cx| this.operate(Command::Refresh, false, cx)),
                    ),
            )
            .child(
                Button::new("automation-new-job")
                    .compact()
                    .icon(IconName::Plus)
                    .label("New job")
                    .disabled(self.locked() || editing || !self.snapshot.loaded)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.open_job(None, false, window, cx)),
                    ),
            )
            .child(
                Button::new("automation-new-schedule")
                    .compact()
                    .primary()
                    .icon(IconName::Plus)
                    .label("New schedule")
                    .disabled(
                        self.locked()
                            || editing
                            || !self.snapshot.loaded
                            || self.snapshot.jobs.is_empty(),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        let job = this.snapshot.jobs.first().map(|job| job.id.clone());
                        this.open_schedule(None, job, window, cx)
                    })),
            )
    }

    fn forecast_page(&self) -> bool {
        self.shell_navigation
            && self.pane == Pane::Schedules
            && self.form.is_none()
            && self.schedule_detail.is_none()
            && self.snapshot.loaded
    }

    pub(crate) fn sidebar_footer(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.forecast_page().then(|| {
            v_flex()
                .gap(zpx(8.))
                .p(zpx(10.))
                .border_t_1()
                .border_color(cx.theme().border)
                .child(self.commands(cx))
                .children(self.idle_connection().then(|| self.connection_label(cx)))
                .into_any_element()
        })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let panes = [Pane::Jobs, Pane::Schedules, Pane::History];
        let view = cx.entity().downgrade();
        // A segmented switch reads as navigation, apart from the command buttons.
        let tabs = TabBar::new("automation-panes")
            .segmented()
            .selected_index(
                panes
                    .iter()
                    .position(|pane| *pane == self.pane)
                    .unwrap_or(0),
            )
            .on_click(move |index, _, cx| {
                if let Some(pane) = panes.get(*index).copied() {
                    crate::view_activity::record(cx);
                    let _ = view.update(cx, |this, cx| this.select_pane(pane, cx));
                }
            })
            .children(["Jobs", "Schedules", "History"].map(|label| Tab::new().label(label)));
        let header = h_flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .debug_selector(|| "automation-primary-controls".into())
            .justify_between()
            .pb(zpx(10.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_size(zpx(16.))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child(match self.pane {
                        Pane::Jobs => "Jobs",
                        Pane::Schedules => "Schedules",
                        Pane::History => "Runs",
                    }),
            )
            .child(self.commands(cx));
        v_flex()
            .gap_3()
            .child(header)
            .children((!self.shell_navigation).then(|| {
                div()
                    .debug_selector(|| "automation-panes".into())
                    .child(tabs)
            }))
            .into_any_element()
    }

    fn idle_connection(&self) -> bool {
        self.handle.is_some() && self.snapshot.connected && self.snapshot.phase == Phase::Idle
    }

    fn connection_label(&self, cx: &App) -> gpui_kit::Div {
        let theme = cx.theme();
        let snapshot = &self.snapshot;
        let connection = if self.handle.is_none() {
            "Not started"
        } else if snapshot.connected {
            "Connected"
        } else if snapshot.loaded {
            "Offline · showing the last loaded data"
        } else if snapshot.connection_error.is_some() {
            "Offline"
        } else {
            "Connecting…"
        };
        div()
            .text_size(zpx(12.))
            .whitespace_normal()
            .text_color(theme.muted_foreground)
            .child(format!("{connection} · {}", phase_label(snapshot.phase)))
    }

    fn render_status(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let snapshot = &self.snapshot;
        let mut status = v_flex().gap_2().children(
            (!self.forecast_page() || !self.idle_connection()).then(|| self.connection_label(cx)),
        );
        if let Some(notice) = &snapshot.notice {
            status = status.child(div().whitespace_normal().child(notice.clone()));
        }
        let mut errors: Vec<&String> = Vec::new();
        for error in [
            snapshot.connection_error.as_ref(),
            snapshot.dispatch_error.as_ref(),
            snapshot.error.as_ref(),
            self.error.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            // A failed command reports the same text through its reply.
            if !errors.contains(&error) {
                errors.push(error);
            }
        }
        for error in errors {
            status = status.child(
                div()
                    .whitespace_normal()
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }
        if let Some(edit) = &snapshot.edit {
            status = status.child(self.render_edit_recovery(edit.kind, cx));
        }
        if let Some(trigger) = &snapshot.trigger {
            let job = self.job_name(&trigger.job_id).to_owned();
            status = status.child(self.render_trigger_recovery(job, cx));
        }
        if snapshot.phase == Phase::Attention
            && let Some(run) = snapshot.active_run.clone()
        {
            // Reachable even when the run has left the recent History window.
            let warning = cx.theme().warning;
            status = status.child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .rounded_md()
                    .border_color(warning)
                    .debug_selector(|| "automation-dispatch-recovery".into())
                    .child(div().whitespace_normal().child(format!(
                        "Run {run} could not be settled safely after a restart or lost reply, so no other run starts. It is never started again. Cancel it to continue."
                    )))
                    .child(
                        Button::new("automation-cancel-stuck")
                            .label("Cancel stuck run")
                            .disabled(self.busy)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.operate(Command::Cancel(run.clone()), false, cx)
                            })),
                    ),
            );
        }
        status.into_any_element()
    }

    fn render_edit_recovery(&self, kind: ChangeKind, cx: &mut Context<Self>) -> AnyElement {
        let acknowledged = self.snapshot.edit_acknowledged;
        let action = match kind {
            ChangeKind::CreateJob => "Create job",
            ChangeKind::UpdateJob => "Update job",
            ChangeKind::DeleteJob => "Delete job",
            ChangeKind::CreateSchedule => "Create schedule",
            ChangeKind::UpdateSchedule => "Update schedule",
            ChangeKind::DeleteSchedule => "Delete schedule",
            ChangeKind::CancelRun => "Cancel run",
        };
        let message = if acknowledged {
            format!("{action} was confirmed. Finish local cleanup before the next change.")
        } else {
            format!(
                "{action} has an unknown outcome. It may already have been applied, so it is never sent again. Refresh to check, then discard the local copy."
            )
        };
        let mut buttons = h_flex().flex_wrap().gap_2();
        if acknowledged {
            buttons = buttons.child(
                Button::new("automation-edit-cleanup")
                    .label("Finish cleanup")
                    .disabled(self.busy)
                    .on_click(
                        cx.listener(|this, _, _, cx| this.operate(Command::ClearEdit, false, cx)),
                    ),
            );
        } else if self.discard_confirm {
            buttons = buttons
                .child(
                    Button::new("automation-edit-discard-confirm")
                        .label("Discard local copy")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.discard_confirm = false;
                            this.operate(Command::DiscardEdit, false, cx)
                        })),
                )
                .child(
                    Button::new("automation-edit-discard-cancel")
                        .label("Keep it")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.discard_confirm = false;
                            cx.notify();
                        })),
                );
        } else {
            buttons = buttons.child(
                Button::new("automation-edit-discard")
                    .label("Discard…")
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.discard_confirm = true;
                        cx.notify();
                    })),
            );
        }
        v_flex()
            .gap_2()
            .p_3()
            .border_1()
            .rounded_md()
            .border_color(cx.theme().warning)
            .debug_selector(|| "automation-edit-recovery".into())
            .child(div().whitespace_normal().child(message))
            .child(buttons)
            .into_any_element()
    }

    fn render_trigger_recovery(&self, job: String, cx: &mut Context<Self>) -> AnyElement {
        let receipt = self.snapshot.trigger_receipt.clone();
        let message = match &receipt {
            Some(receipt) => format!(
                "The run request for {job} is confirmed as run {}. Dismiss it to queue another.",
                receipt.run_id
            ),
            None => format!(
                "A run request for {job} has an unknown outcome or was rejected. Check again, retry the same request (the server accepts it at most once), or discard it."
            ),
        };
        let mut buttons = h_flex().flex_wrap().gap_2();
        if receipt.is_some() {
            buttons =
                buttons.child(
                    Button::new("automation-trigger-clear")
                        .label("Dismiss")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.operate(Command::ClearTrigger, false, cx)
                        })),
                );
        } else {
            buttons = buttons
                .child(
                    Button::new("automation-trigger-check")
                        .label("Check again")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.operate(Command::ReconcileTrigger, false, cx)
                        })),
                )
                .child(
                    Button::new("automation-trigger-retry")
                        .label("Retry same request")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.operate(Command::RetryTrigger, false, cx)
                        })),
                );
            buttons = if self.trigger_discard_confirm {
                buttons
                    .child(
                        Button::new("automation-trigger-discard-confirm")
                            .label("Discard request")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.trigger_discard_confirm = false;
                                this.operate(Command::DiscardTrigger, false, cx)
                            })),
                    )
                    .child(
                        Button::new("automation-trigger-discard-cancel")
                            .label("Keep request")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.trigger_discard_confirm = false;
                                cx.notify();
                            })),
                    )
            } else {
                buttons.child(
                    Button::new("automation-trigger-discard")
                        .label("Discard…")
                        .disabled(self.busy)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.trigger_discard_confirm = true;
                            cx.notify();
                        })),
                )
            };
        }
        v_flex()
            .gap_2()
            .p_3()
            .border_1()
            .rounded_md()
            .border_color(cx.theme().warning)
            .debug_selector(|| "automation-trigger-recovery".into())
            .child(div().whitespace_normal().child(message))
            .child(buttons)
            .into_any_element()
    }

    fn labeled(label: &'static str, field: impl IntoElement) -> gpui_kit::Div {
        v_flex().gap_1().child(div().child(label)).child(field)
    }

    fn choice<T: Copy + PartialEq + 'static>(
        id: &'static str,
        options: &[(T, &'static str)],
        current: T,
        disabled: bool,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Form, T) + Copy + 'static,
    ) -> gpui_kit::Div {
        let mut row = h_flex().flex_wrap().gap_2();
        for (index, (value, label)) in options.iter().copied().enumerate() {
            row = row.child(
                Button::new((id, index))
                    .label(label)
                    .selected(current == value)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(form) = &mut this.form {
                            set(form, value);
                        }
                        cx.notify();
                    })),
            );
        }
        row
    }

    fn render_form(&self, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy;
        let input = |name: &str| Input::new(&form.fields[name]).disabled(busy);
        let text = |name: &str| Textarea::new(&form.text[name]).disabled(busy);
        let creating = form.target.is_none();
        let title = match (form.kind, creating) {
            (FormKind::Job, true) => "New job",
            (FormKind::Job, false) => "Edit job",
            (FormKind::Schedule, true) => "New schedule",
            (FormKind::Schedule, false) => "Edit schedule",
        };
        let mut body = v_flex()
            .gap_3()
            .p_3()
            .border_1()
            .rounded_md()
            .border_color(cx.theme().border)
            .debug_selector(|| "automation-editor".into())
            // Save stays reachable above long command and parameter fields.
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .debug_selector(|| "automation-editor-actions".into())
                    .child(div().text_lg().child(title))
                    .child(
                        Button::new("automation-save")
                            .label("Save")
                            .disabled(self.locked())
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                    .child(
                        Button::new("automation-cancel-edit")
                            .label("Close")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.form = None;
                                this.error = None;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Self::labeled("Name", input("name"))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(Self::labeled("Description", input("description"))),
                    ),
            );
        match form.kind {
            FormKind::Job => {
                let worker_locked = busy || !creating;
                body = body.child(Self::labeled(
                    "Worker",
                    v_flex()
                        .gap_1()
                        .child(Self::choice(
                            "automation-worker",
                            &[
                                (WorkerType::Exec, worker_label(WorkerType::Exec)),
                                (WorkerType::Ai, worker_label(WorkerType::Ai)),
                                (WorkerType::Skill, worker_label(WorkerType::Skill)),
                            ],
                            form.worker,
                            worker_locked,
                            cx,
                            |form, value| {
                                if form.target.is_none() {
                                    form.worker = value;
                                }
                            },
                        ))
                        .children((!creating).then(|| {
                            div()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child("Worker type cannot be changed after creation.")
                        })),
                ));
                body = match form.worker {
                    WorkerType::Exec => body
                        .child(Self::labeled("Command", text("command")))
                        .child(Self::labeled(
                            "Shell",
                            Self::choice(
                                "automation-shell",
                                &[
                                    (Shell::Powershell, shell_label(Shell::Powershell)),
                                    (Shell::Bash, shell_label(Shell::Bash)),
                                    (Shell::Cmd, shell_label(Shell::Cmd)),
                                ],
                                form.shell,
                                busy,
                                cx,
                                |form, value| form.shell = value,
                            ),
                        ))
                        .child(Self::labeled("Working directory (optional)", input("cwd")))
                        .child(Self::labeled(
                            "Timeout in milliseconds (optional)",
                            input("timeout"),
                        ))
                        .child(Self::labeled(
                            "Environment (JSON object of names and string values, optional)",
                            text("env"),
                        )),
                    WorkerType::Ai => {
                        let configured_accounts: Vec<String> = if cx.has_global::<Settings>() {
                            Settings::global(cx)
                                .config
                                .github
                                .accounts
                                .iter()
                                .map(|account| account.username.clone())
                                .filter(|name| !name.is_empty())
                                .collect()
                        } else {
                            vec![]
                        };
                        let selected_account = form.ai_account.clone();
                        let account_label = if selected_account.is_empty() {
                            "Active CLI account".to_owned()
                        } else {
                            selected_account.clone()
                        };
                        let view_acct = cx.entity().downgrade();
                        let account_dropdown = Button::new("automation-ai-account")
                            .label(account_label)
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                let view = view_acct.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("Active CLI account")
                                        .checked(selected_account.is_empty())
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                if let Some(form) = &mut this.form {
                                                    form.ai_account.clear();
                                                }
                                                this.refresh_ai_models(String::new(), cx);
                                            });
                                        }),
                                );
                                for account in &configured_accounts {
                                    let acct = account.clone();
                                    let checked = selected_account == acct;
                                    let view = view_acct.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(acct.clone()).checked(checked).on_click(
                                            move |_, _, cx| {
                                                let acct = acct.clone();
                                                let _ = view.update(cx, |this, cx| {
                                                    if let Some(form) = &mut this.form {
                                                        form.ai_account = acct.clone();
                                                    }
                                                    this.refresh_ai_models(acct, cx);
                                                });
                                            },
                                        ),
                                    );
                                }
                                menu
                            });
                        let current_model = form
                            .fields
                            .get("model")
                            .map(|f| f.read(cx).value().to_string())
                            .unwrap_or_default();
                        let models_snapshot = self.ai_models.clone();
                        let model_input_entity = form.fields["model"].clone();
                        let model_picker = Button::new("automation-ai-model-picker")
                            .label(if self.ai_models_loading {
                                "Loading models…"
                            } else if models_snapshot.is_empty() {
                                "Pick discovered model"
                            } else {
                                "Choose model"
                            })
                            .disabled(busy || self.ai_models_loading)
                            .dropdown_menu(move |mut menu, _, _| {
                                let input = model_input_entity.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("Default model")
                                        .checked(current_model.is_empty())
                                        .on_click(move |_, window, cx| {
                                            input.update(cx, |state, cx| {
                                                state.set_value(String::new(), window, cx)
                                            });
                                        }),
                                );
                                for model in &models_snapshot {
                                    let id = model.id.clone();
                                    let label = if model.is_disabled {
                                        format!("{} (disabled)", model.name)
                                    } else {
                                        format!("{} ({})", model.name, model.id)
                                    };
                                    let input = model_input_entity.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(label)
                                            .checked(current_model == id)
                                            .disabled(model.is_disabled)
                                            .on_click(move |_, window, cx| {
                                                let id = id.clone();
                                                input.update(cx, |state, cx| {
                                                    state.set_value(id, window, cx)
                                                });
                                            }),
                                    );
                                }
                                menu
                            });
                        let refresh_account = form.ai_account.clone();
                        let refresh_models_btn = Button::new("automation-ai-models-refresh")
                            .label(if self.ai_models_loading {
                                "Refreshing…"
                            } else {
                                "Refresh models"
                            })
                            .disabled(busy || self.ai_models_loading)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.refresh_ai_models(refresh_account.clone(), cx);
                            }));
                        let current_repo = form
                            .fields
                            .get("repository")
                            .map(|f| f.read(cx).value().to_string())
                            .unwrap_or_default();
                        let bookmarked = self.snapshot.bookmarked_repos.clone();
                        let repo_input_entity = form.fields["repository"].clone();
                        let repo_picker = Button::new("automation-ai-repo-picker")
                            .label(if bookmarked.is_empty() {
                                "No bookmarked repos"
                            } else {
                                "Pick bookmarked repo"
                            })
                            .disabled(busy || bookmarked.is_empty())
                            .dropdown_menu(move |mut menu, _, _| {
                                let input = repo_input_entity.clone();
                                menu = menu.item(
                                    PopupMenuItem::new("None (no repo context)")
                                        .checked(current_repo.is_empty())
                                        .on_click(move |_, window, cx| {
                                            input.update(cx, |state, cx| {
                                                state.set_value(String::new(), window, cx)
                                            });
                                        }),
                                );
                                for slug in &bookmarked {
                                    let slug_val = slug.clone();
                                    let input = repo_input_entity.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(slug_val.clone())
                                            .checked(current_repo == slug_val)
                                            .on_click(move |_, window, cx| {
                                                let slug_val = slug_val.clone();
                                                input.update(cx, |state, cx| {
                                                    state.set_value(slug_val, window, cx)
                                                });
                                            }),
                                    );
                                }
                                menu
                            });
                        body.child(Self::labeled("Prompt", text("prompt")))
                            .child(Self::labeled(
                                "GitHub Account",
                                h_flex()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(account_dropdown)
                                    .child(
                                        div()
                                            .text_sm()
                                            .text_color(cx.theme().muted_foreground)
                                            .child(
                                                "Account determines billing and available models",
                                            ),
                                    ),
                            ))
                            .child(Self::labeled(
                                "Model (optional)",
                                v_flex()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .flex_wrap()
                                            .gap_2()
                                            .child(model_picker)
                                            .child(refresh_models_btn),
                                    )
                                    .children(self.ai_models_error.as_ref().map(|err| {
                                        div()
                                            .text_sm()
                                            .text_color(cx.theme().danger)
                                            .child(err.clone())
                                    }))
                                    .child(input("model")),
                            ))
                            .child(Self::labeled(
                                "Target repository (owner/name, optional)",
                                v_flex()
                                    .gap_2()
                                    .child(h_flex().gap_2().child(repo_picker))
                                    .child(input("repository")),
                            ))
                            .child(Self::labeled(
                                "Timeout in milliseconds (optional)",
                                input("timeout"),
                            ))
                    }
                    WorkerType::Skill => body
                        .child(Self::labeled("Skill name", input("skillName")))
                        .child(Self::labeled("Action (optional)", input("action")))
                        .child(Self::labeled("Parameters (JSON, optional)", text("params")))
                        .child(Self::labeled(
                            "Timeout in milliseconds (optional)",
                            input("timeout"),
                        )),
                };
                body = body.child(Self::labeled(
                    "Input parameters (JSON array, optional)",
                    text("inputParams"),
                ));
            }
            FormKind::Schedule => {
                if let (true, Some(select)) = (creating, &form.job_select) {
                    body = body.child(Self::labeled(
                        "Job",
                        div().max_w(zpx(420.)).child(
                            Select::new(select)
                                .placeholder("Choose a job")
                                .search_placeholder("Search jobs")
                                .disabled(busy),
                        ),
                    ));
                } else {
                    let job = form
                        .job_id
                        .as_deref()
                        .map(|id| self.job_name(id))
                        .unwrap_or("Deleted job");
                    body = body.child(Self::labeled("Job", div().child(job.to_owned())));
                }
                let cron_text = form.fields["cron"].read(cx).value().to_string();
                let cron_preview = describe_cron(&cron_text);
                let builder = &form.cron_builder;
                let preset_buttons = h_flex()
                    .flex_wrap()
                    .gap_1()
                    .debug_selector(|| "automation-cron-presets".into())
                    .children(
                        CronFrequency::ALL
                            .into_iter()
                            .enumerate()
                            .map(|(idx, freq)| {
                                Button::new(("automation-cron-preset", idx))
                                    .small()
                                    .label(freq.label())
                                    .selected(builder.frequency == freq)
                                    .disabled(busy)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        if let Some(form) = &mut this.form {
                                            form.apply_cron_builder(window, cx, |state| {
                                                state.frequency = freq;
                                            });
                                        }
                                        cx.notify();
                                    }))
                            }),
                    );
                let mut picker_row = h_flex().flex_wrap().items_center().gap_2();
                let show_hour = matches!(
                    builder.frequency,
                    CronFrequency::Daily | CronFrequency::Weekly | CronFrequency::Monthly
                );
                let show_minute = matches!(
                    builder.frequency,
                    CronFrequency::Hourly
                        | CronFrequency::Daily
                        | CronFrequency::Weekly
                        | CronFrequency::Monthly
                );
                if show_hour {
                    let cur_hour = builder.hour;
                    let view = cx.entity().downgrade();
                    picker_row = picker_row.child(
                        Button::new("automation-cron-hour")
                            .small()
                            .label(format!("Hour: {:02}", cur_hour))
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                for h in 0u8..24 {
                                    let view = view.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(format!("{h:02}:00"))
                                            .checked(cur_hour == h)
                                            .on_click(move |_, window, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    if let Some(form) = &mut this.form {
                                                        form.apply_cron_builder(
                                                            window,
                                                            cx,
                                                            |state| state.hour = h,
                                                        );
                                                    }
                                                    cx.notify();
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    );
                }
                if show_minute {
                    let cur_min = builder.minute;
                    let minutes = cron_minute_options(builder.frequency);
                    let view = cx.entity().downgrade();
                    picker_row = picker_row.child(
                        Button::new("automation-cron-minute")
                            .small()
                            .label(format!("Min: :{:02}", cur_min))
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                menu = menu.scrollable(true).max_h(gpui_kit::px(280.));
                                for m in &minutes {
                                    let m = *m;
                                    let view = view.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(format!(":{m:02}"))
                                            .checked(cur_min == m)
                                            .on_click(move |_, window, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    if let Some(form) = &mut this.form {
                                                        form.apply_cron_builder(
                                                            window,
                                                            cx,
                                                            |state| state.minute = m,
                                                        );
                                                    }
                                                    cx.notify();
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    );
                }
                if builder.frequency == CronFrequency::Weekly {
                    for (day_num, label) in [
                        (0u8, "Sun"),
                        (1, "Mon"),
                        (2, "Tue"),
                        (3, "Wed"),
                        (4, "Thu"),
                        (5, "Fri"),
                        (6, "Sat"),
                    ] {
                        let active = builder.selected_days.contains(&day_num);
                        picker_row = picker_row.child(
                            Button::new(("automation-cron-dow", day_num as usize))
                                .small()
                                .label(label)
                                .selected(active)
                                .disabled(busy)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    if let Some(form) = &mut this.form {
                                        form.apply_cron_builder(window, cx, |state| {
                                            if let Some(pos) = state
                                                .selected_days
                                                .iter()
                                                .position(|d| *d == day_num)
                                            {
                                                if state.selected_days.len() > 1 {
                                                    state.selected_days.remove(pos);
                                                }
                                            } else {
                                                state.selected_days.push(day_num);
                                            }
                                        });
                                    }
                                    cx.notify();
                                })),
                        );
                    }
                }
                if builder.frequency == CronFrequency::Monthly {
                    let cur_dom = builder.day_of_month;
                    let view = cx.entity().downgrade();
                    picker_row = picker_row.child(
                        Button::new("automation-cron-dom")
                            .small()
                            .label(format!("Day of month: {cur_dom}"))
                            .disabled(busy)
                            .dropdown_menu(move |mut menu, _, _| {
                                for day in 1u8..=31 {
                                    let view = view.clone();
                                    menu = menu.item(
                                        PopupMenuItem::new(format!("Day {day}"))
                                            .checked(cur_dom == day)
                                            .on_click(move |_, window, cx| {
                                                let _ = view.update(cx, |this, cx| {
                                                    if let Some(form) = &mut this.form {
                                                        form.apply_cron_builder(
                                                            window,
                                                            cx,
                                                            |state| state.day_of_month = day,
                                                        );
                                                    }
                                                    cx.notify();
                                                });
                                            }),
                                    );
                                }
                                menu
                            }),
                    );
                }
                let cron_section = v_flex()
                    .gap_1()
                    .child(preset_buttons)
                    .children((show_hour || show_minute).then_some(picker_row))
                    .child(
                        h_flex()
                            .flex_wrap()
                            .items_center()
                            .gap_2()
                            .child(div().w(zpx(220.0)).child(input("cron")))
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(cx.theme().muted_foreground)
                                    .debug_selector(|| "automation-cron-preview".into())
                                    .child(format!("Preview: {cron_preview}")),
                            ),
                    );
                body = body
                    .child(Self::labeled(
                        "Cron (minute hour day month weekday)",
                        cron_section,
                    ))
                    .child(Self::labeled("Timezone (IANA name)", input("timezone")))
                    .child(Self::labeled(
                        "When missed",
                        Self::choice(
                            "automation-policy",
                            &[
                                (MissedPolicy::Skip, policy_label(MissedPolicy::Skip)),
                                (MissedPolicy::Last, policy_label(MissedPolicy::Last)),
                                (MissedPolicy::Catchup, policy_label(MissedPolicy::Catchup)),
                            ],
                            form.policy,
                            busy,
                            cx,
                            |form, value| form.policy = value,
                        ),
                    ))
                    .child(Self::labeled(
                        "State",
                        Self::choice(
                            "automation-enabled",
                            &[(true, "Enabled"), (false, "Paused")],
                            form.enabled,
                            busy,
                            cx,
                            |form, value| form.enabled = value,
                        ),
                    ))
                    .child(Self::labeled("Parameters (JSON, optional)", text("params")));
            }
        }
        body.into_any_element()
    }

    fn render_confirmations(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((kind, _, name)) = &self.deletion {
            let (what, confirm) = if *kind == ChangeKind::DeleteJob {
                (
                    format!("{name} and its schedules will be removed."),
                    "Delete job",
                )
            } else {
                (format!("{name} will be removed."), "Delete schedule")
            };
            return Some(
                v_flex()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().danger)
                    .debug_selector(|| "automation-delete-confirmation".into())
                    .child(div().whitespace_normal().child(what))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("automation-delete-confirm")
                                    .danger()
                                    .label(confirm)
                                    .disabled(self.locked())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        if let Some((kind, id, _)) = this.deletion.clone() {
                                            this.operate(
                                                Command::Save(kind, serde_json::json!({"id": id})),
                                                true,
                                                cx,
                                            );
                                        }
                                    })),
                            )
                            .child(
                                Button::new("automation-delete-cancel")
                                    .label("Keep")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.deletion = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }
        // The cleanup prompt belongs to History's run list only.
        if self.cleanup_confirm && self.pane == Pane::History && self.form.is_none() {
            return Some(
                v_flex()
                    .gap_2()
                    .p_3()
                    .border_1()
                    .rounded_md()
                    .border_color(cx.theme().danger)
                    .debug_selector(|| "automation-cleanup-confirmation".into())
                    .child(div().whitespace_normal().child(
                        "Delete completed, failed and cancelled runs older than 7 days? Up to 500 are deleted at a time.",
                    ))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("automation-cleanup-confirm")
                                    .danger()
                                    .label("Delete")
                                    .disabled(self.locked())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        // Closed before it is sent: one click, one request.
                                        this.cleanup_confirm = false;
                                        this.operate(Command::Cleanup, false, cx);
                                    })),
                            )
                            .child(
                                Button::new("automation-cleanup-cancel")
                                    .label("Cancel")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.cleanup_confirm = false;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            );
        }
        let (_, name) = self.run_target.as_ref()?;
        Some(
            v_flex()
                .gap_2()
                .p_3()
                .border_1()
                .rounded_md()
                .border_color(cx.theme().border)
                .debug_selector(|| "automation-run-input".into())
                .child(div().whitespace_normal().child(format!("Run {name} now")))
                .child(Textarea::new(&self.run_input).disabled(self.busy))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("automation-run-confirm")
                                .label("Queue run")
                                .disabled(self.locked())
                                .on_click(cx.listener(|this, _, _, cx| this.queue_run(cx))),
                        )
                        .child(
                            Button::new("automation-run-cancel")
                                .label("Close")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.run_target = None;
                                    cx.notify();
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    fn row(index: usize, prefix: &'static str, cx: &App) -> gpui_kit::Div {
        v_flex()
            .debug_selector(move || format!("{prefix}-{index}"))
            .gap(zpx(6.))
            .p(zpx(12.))
            .rounded(zpx(6.))
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
    }

    fn render_jobs(&self, cx: &mut Context<Self>) -> AnyElement {
        let jobs: Vec<Job> = self
            .snapshot
            .jobs
            .iter()
            .filter(|job| {
                self.matches(&job.name, cx)
                    || self.matches(job.description.as_deref().unwrap_or(""), cx)
                    || self.matches(&job_summary(job), cx)
            })
            .cloned()
            .collect();
        let mut list = v_flex().gap_3();
        if jobs.is_empty() {
            list = list.child(
                div()
                    .whitespace_normal()
                    .child(if self.snapshot.jobs.is_empty() {
                        "No jobs yet. Create one to run commands, prompts or skills."
                    } else {
                        "No jobs match the filter."
                    }),
            );
        }
        let locked = self.locked() || self.form.is_some();
        for (index, job) in jobs.iter().enumerate() {
            let schedules = self
                .snapshot
                .schedules
                .iter()
                .filter(|schedule| schedule.job_id == job.id)
                .count();
            let (run, edit, copy, schedule, delete, runs_id) = (
                job.clone(),
                job.clone(),
                job.clone(),
                job.id.clone(),
                job.clone(),
                job.id.clone(),
            );
            let runs_open = self.job_runs_id.as_deref() == Some(job.id.as_str());
            let mut row = Self::row(index, "automation-job-row", cx)
                .child(
                    div()
                        .whitespace_normal()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(job.name.clone()),
                )
                .child(
                    div()
                        .whitespace_normal()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!(
                            "{} · {schedules} schedule{}",
                            worker_label(job.worker_type),
                            if schedules == 1 { "" } else { "s" }
                        )),
                )
                .child(
                    div()
                        .whitespace_normal()
                        .text_color(cx.theme().muted_foreground)
                        .font_family(cx.theme().mono_font_family.clone())
                        .child(job_summary(job)),
                );
            if let Some(description) = job.description.as_ref().filter(|text| !text.is_empty()) {
                row = row.child(div().whitespace_normal().child(description.clone()));
            }
            row = row.child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new(("automation-job-run", index))
                            .label("Run now")
                            .disabled(locked)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.run_target = Some((run.id.clone(), run.name.clone()));
                                this.run_input
                                    .update(cx, |input, cx| input.set_value("", window, cx));
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new(("automation-job-edit", index))
                            .label("Edit")
                            .disabled(locked)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_job(Some(edit.clone()), false, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("automation-job-duplicate", index))
                            .label("Duplicate")
                            .disabled(locked)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_job(Some(copy.clone()), true, window, cx)
                            })),
                    )
                    .child(
                        Button::new(("automation-job-schedule", index))
                            .label("Schedule")
                            .disabled(locked)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_schedule(None, Some(schedule.clone()), window, cx)
                            })),
                    )
                    .child(
                        Button::new(("automation-job-runs", index))
                            .label(if runs_open {
                                "Hide recent runs"
                            } else {
                                "Recent runs"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let next = (this.job_runs_id.as_deref() != Some(runs_id.as_str()))
                                    .then(|| runs_id.clone());
                                this.set_job_runs(next, cx);
                            })),
                    )
                    .child(
                        Button::new(("automation-job-delete", index))
                            .label("Delete")
                            .disabled(locked)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.deletion = Some((
                                    ChangeKind::DeleteJob,
                                    delete.id.clone(),
                                    delete.name.clone(),
                                ));
                                cx.notify();
                            })),
                    ),
            );
            if runs_open {
                let mut panel = v_flex()
                    .gap_1()
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().muted)
                    .debug_selector(|| "automation-job-recent-runs".into())
                    .child(div().text_sm().child("Recent Runs (last 10)"));
                let job_runs = self
                    .snapshot
                    .job_runs
                    .as_ref()
                    .filter(|entry| entry.job_id == job.id);
                match job_runs.and_then(|entry| entry.runs.as_ref()) {
                    None => {
                        panel = panel.child(div().text_color(cx.theme().muted_foreground).child(
                            if job_runs.and_then(|entry| entry.error.as_ref()).is_some() {
                                "Recent runs are unavailable."
                            } else {
                                "Loading recent runs…"
                            },
                        ));
                    }
                    Some(runs) if runs.is_empty() => {
                        panel = panel.child(
                            div()
                                .text_color(cx.theme().muted_foreground)
                                .child("No runs yet for this job."),
                        );
                    }
                    Some(runs) => {
                        let now = jiff::Timestamp::now().as_millisecond() as f64;
                        for (r_idx, run) in runs.iter().enumerate() {
                            let parts = super::schedules::recent_run_parts(run, now);
                            panel = panel.child(
                                h_flex()
                                    .id(("automation-job-run", r_idx))
                                    .flex_wrap()
                                    .gap_3()
                                    .child(
                                        div()
                                            .text_color(Self::status_color(run.status, cx))
                                            .child(status_label(run.status)),
                                    )
                                    .children(parts.into_iter().skip(1).map(|part| {
                                        div().text_color(cx.theme().muted_foreground).child(part)
                                    })),
                            );
                        }
                    }
                }
                row = row.child(panel);
            }
            list = list.child(row);
        }
        list.into_any_element()
    }

    /// A schedule's summary and actions; the list adds Details, the detail
    /// view shows the same row without it.
    pub(super) fn schedule_row(
        &self,
        index: usize,
        schedule: &Schedule,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let locked = self.locked() || self.form.is_some();
        let in_detail = self.schedule_detail.is_some();
        // Times read in the schedule's own zone, next to its cron expression.
        let zone = schedule
            .timezone
            .as_deref()
            .unwrap_or(super::forms::DEFAULT_TIMEZONE);
        let at = |key: &str| {
            schedule
                .extra
                .get(key)
                .and_then(Value::as_f64)
                .map(|ms| schedule_time(ms, zone).unwrap_or_else(|| local_time(ms)))
        };
        let (next, last) = (at("nextRunAt"), at("lastRunAt"));
        let (detail, edit, toggle, delete) = (
            schedule.id.clone(),
            schedule.clone(),
            schedule.clone(),
            schedule.clone(),
        );
        let mut buttons = h_flex().flex_wrap().gap_2();
        if !in_detail {
            buttons = buttons.child(
                Button::new(("automation-schedule-details", index))
                    .label("Details")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        crate::view_activity::record(cx);
                        this.set_schedule_detail(Some(detail.clone()), cx);
                    })),
            );
        }
        buttons = buttons
            .child(
                Button::new(("automation-schedule-edit", index))
                    .label("Edit")
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_schedule(Some(edit.clone()), None, window, cx)
                    })),
            )
            .child(
                Button::new(("automation-schedule-toggle", index))
                    .label(if schedule.enabled { "Pause" } else { "Enable" })
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // An explicit target state, never a retryable toggle.
                        this.operate(
                            Command::Save(
                                ChangeKind::UpdateSchedule,
                                serde_json::json!({"id": toggle.id, "enabled": !toggle.enabled}),
                            ),
                            false,
                            cx,
                        )
                    })),
            )
            .child(
                Button::new(("automation-schedule-delete", index))
                    .label("Delete")
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.deletion = Some((
                            ChangeKind::DeleteSchedule,
                            delete.id.clone(),
                            delete.name.clone(),
                        ));
                        cx.notify();
                    })),
            );
        Self::row(index, "automation-schedule-row", cx)
            .child(div().whitespace_normal().child(format!(
                "{} · {}",
                schedule.name,
                if schedule.enabled {
                    "Enabled"
                } else {
                    "Paused"
                }
            )))
            .child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{} · {} {} · {}",
                        self.job_name(&schedule.job_id),
                        schedule.cron,
                        schedule
                            .timezone
                            .as_deref()
                            .unwrap_or(super::forms::DEFAULT_TIMEZONE),
                        policy_label(schedule.missed_policy)
                    )),
            )
            .child(div().whitespace_normal().child(format!(
                "Next: {} · Last: {}",
                next.unwrap_or_else(|| "Not scheduled".into()),
                last.unwrap_or_else(|| "Never".into())
            )))
            .child(buttons)
    }

    fn render_schedules(&self, cx: &mut Context<Self>) -> AnyElement {
        if self.schedule_detail.is_some() {
            return match self.detail_schedule().cloned() {
                Some(schedule) => self.render_schedule_detail(&schedule, cx),
                None => {
                    v_flex()
                        .gap_3()
                        .child(div().child("Schedule not found."))
                        .child(
                            h_flex().child(
                                Button::new("automation-schedule-back")
                                    .label("All schedules")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_schedule_detail(None, cx)
                                    })),
                            ),
                        )
                        .into_any_element()
                }
            };
        }
        let schedules: Vec<Schedule> = self
            .snapshot
            .schedules
            .iter()
            .filter(|schedule| {
                self.matches(&schedule.name, cx)
                    || self.matches(&schedule.cron, cx)
                    || self.matches(self.job_name(&schedule.job_id), cx)
            })
            .cloned()
            .collect();
        let mut list = v_flex().gap_3();
        if self.snapshot.schedules.is_empty() {
            return self.render_forecast(cx);
        }
        if schedules.is_empty() {
            list = list.child(
                div()
                    .whitespace_normal()
                    .child("No schedules match the filter."),
            );
        }
        for (index, schedule) in schedules.iter().enumerate() {
            let row = self.schedule_row(index, schedule, cx);
            list = list.child(row);
        }
        list.child(self.render_forecast(cx)).into_any_element()
    }

    /// Electron's `ViewModeToggle`: Card view and List view, the chosen one selected.
    fn render_view_toggle(&self, cx: &mut Context<Self>) -> AnyElement {
        let current = self.run_view(cx);
        h_flex()
            .gap_1()
            .debug_selector(|| "automation-run-view".into())
            .children(
                [
                    (ViewMode::Card, IconName::LayoutGrid, "Card view"),
                    (ViewMode::List, IconName::List, "List view"),
                ]
                .into_iter()
                .enumerate()
                .map(|(index, (view, icon, label))| {
                    Button::new(("automation-run-view", index))
                        .icon(icon)
                        .label(label)
                        .selected(current == view)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.choose_run_view(view, None, cx)),
                        )
                }),
            )
            .into_any_element()
    }

    /// Resolved run output text for display, whether it was clipped to the 16 KB
    /// preview, and the full byte length before clipping.
    pub(super) fn run_output_text(&self, run: &Run) -> (String, bool, usize) {
        let live = self
            .snapshot
            .output
            .as_ref()
            .filter(|(id, _)| id == &run.id)
            .map(|(_, text)| text.as_str());
        let owned;
        let text: &str = match live {
            Some(s) => s,
            None => {
                owned = run_output(run).unwrap_or_default();
                &owned
            }
        };
        let total_len = text.len();
        if self.expanded_outputs.contains(&run.id) {
            (text.to_owned(), false, total_len)
        } else {
            let (shown, cut) = bounded_output(text);
            (shown, cut, total_len)
        }
    }

    /// The run's output as Show output reveals it: trailing 16 KB preview by
    /// default for large outputs, with an explicit "Show full output" expansion
    /// so earlier bytes are never dropped.
    fn render_run_output(&self, run: &Run, cx: &mut Context<Self>) -> gpui_kit::Div {
        let expanded = self.expanded_outputs.contains(&run.id);
        let (shown, cut, total_len) = self.run_output_text(run);
        let shown = SharedString::from(shown);
        let is_long = total_len > OUTPUT_LIMIT;
        let run_id_for_toggle = run.id.clone();
        let total_size_label = buddy_core::data_cache::format_bytes(total_len as u64);
        let completed = run
            .extra
            .get("completedAt")
            .and_then(Value::as_f64)
            .map(local_time);
        let input_json = run
            .input
            .as_ref()
            .filter(|v| !v.is_null())
            .and_then(|v| serde_json::to_string_pretty(v).ok());
        let mut timestamps = format!("Started: {}", local_time(run.started_at));
        if let Some(done) = completed {
            timestamps.push_str(&format!(" · Completed: {done}"));
        }
        v_flex()
            .gap_1()
            .p_2()
            .rounded_md()
            .bg(cx.theme().muted)
            .debug_selector(|| "automation-run-output".into())
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(timestamps),
            )
            .children(input_json.map(|json| {
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child("Input"),
                    )
                    .child(
                        div()
                            .whitespace_normal()
                            .font_family(cx.theme().mono_font_family.clone())
                            .child(SharedString::from(json)),
                    )
            }))
            .children(is_long.then(|| {
                let run_id = run_id_for_toggle.clone();
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(if cut {
                                format!("Showing trailing 16 KB of {total_size_label}.")
                            } else {
                                format!("Showing full output ({total_size_label}).")
                            }),
                    )
                    .child(
                        Button::new(SharedString::from(format!(
                            "automation-toggle-full-output-{}",
                            run.id
                        )))
                        .small()
                        .label(if cut {
                            format!("Show full output ({total_size_label})")
                        } else {
                            "Show recent 16 KB".into()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded_outputs.remove(&run_id) {
                                this.expanded_outputs.insert(run_id.clone());
                            }
                            cx.notify();
                        })),
                    )
            }))
            .child(if shown.is_empty() {
                div()
                    .whitespace_normal()
                    .child(SharedString::from(if run.status.is_active() {
                        "Waiting for output…"
                    } else {
                        "No output."
                    }))
                    .into_any_element()
            } else if expanded {
                div()
                    .id(SharedString::from(format!(
                        "automation-run-full-output-{}",
                        run.id
                    )))
                    .aria_label(shown.clone())
                    .max_h(zpx(480.))
                    .overflow_y_scroll()
                    .whitespace_normal()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(shown)
                    .test_support()
                    .into_any_element()
            } else {
                // Shell output is data: show it in the theme's monospace face.
                div()
                    .whitespace_normal()
                    .font_family(cx.theme().mono_font_family.clone())
                    .child(shown)
                    .into_any_element()
            })
    }

    fn status_color(status: RunStatus, cx: &App) -> gpui_kit::Hsla {
        match status {
            RunStatus::Failed => cx.theme().danger,
            RunStatus::Completed => cx.theme().success,
            RunStatus::Running | RunStatus::Pending => cx.theme().info,
            RunStatus::Cancelled => cx.theme().warning,
        }
    }

    pub(super) fn toggle_output(&mut self, id: &str, cx: &mut Context<Self>) {
        self.expanded_outputs.clear();
        if self.selected_run.as_deref() == Some(id) {
            self.selected_run = None;
        } else {
            self.selected_run = Some(id.to_owned());
        }
        cx.notify();
    }

    /// One run in the card layout (Electron's `RunCard`): status and job, how and when it
    /// started, any error, Show output and Cancel run.
    fn render_run_card(&self, index: usize, run: &Run, cx: &mut Context<Self>) -> gpui_kit::Div {
        let selected = self.selected_run.as_deref() == Some(run.id.as_str());
        let trigger = match run.extra.get("triggeredBy").and_then(Value::as_str) {
            Some("schedule") => "Scheduled",
            Some("api") => "API",
            _ if run.schedule_id.is_some() => "Scheduled",
            _ => "Manual",
        };
        let schedule_badge = run
            .schedule_id
            .as_deref()
            .and_then(|id| self.schedule_name(id))
            .map(|name| format!("via {name}"));
        let duration = run_duration(run)
            .map(|text| format!(" · {text}"))
            .unwrap_or_default();
        let (toggle, cancel) = (run.id.clone(), run.id.clone());
        let mut buttons = h_flex().flex_wrap().gap_2().child(
            Button::new(("automation-run-details", index))
                .label(if selected {
                    "Hide output"
                } else {
                    "Show output"
                })
                .on_click(cx.listener(move |this, _, _, cx| this.toggle_output(&toggle, cx))),
        );
        if run.status.is_active() {
            buttons = buttons.child(
                Button::new(("automation-run-cancel", index))
                    .label("Cancel run")
                    .disabled(self.locked())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.operate(Command::Cancel(cancel.clone()), false, cx)
                    })),
            );
        }
        let mut row = v_flex()
            .debug_selector(move || format!("automation-run-row-{index}"))
            .gap_1()
            .p_3()
            .border_1()
            .rounded_md()
            .border_color(cx.theme().border)
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .text_color(Self::status_color(run.status, cx))
                            .child(status_label(run.status)),
                    )
                    .child(div().child(self.job_name(&run.job_id).to_owned()))
                    .children(schedule_badge.map(|badge| {
                        div()
                            .text_sm()
                            .px_2()
                            .rounded_sm()
                            .bg(cx.theme().muted)
                            .text_color(cx.theme().muted_foreground)
                            .child(badge)
                    })),
            )
            .child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().muted_foreground)
                    .child(format!(
                        "{trigger} · started {}{duration}",
                        local_time(run.started_at)
                    )),
            );
        if let Some(error) = &run.error {
            row = row.child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .child(error.clone()),
            );
        }
        row = row.child(buttons);
        if selected {
            row = row.child(self.render_run_output(run, cx));
        }
        row
    }

    /// The list layout's column header (Electron's `RunListTable`).
    fn render_run_list_header(cx: &App) -> gpui_kit::Div {
        Self::run_list_columns(
            div().child("Name"),
            div().child("Status"),
            div().child("Duration"),
            div().child("Triggered"),
        )
        .debug_selector(|| "automation-run-list-header".into())
        .pb_1()
        .border_b_1()
        .border_color(cx.theme().border)
        .text_color(cx.theme().muted_foreground)
    }

    fn run_list_columns(
        name: impl IntoElement,
        status: impl IntoElement,
        duration: impl IntoElement,
        triggered: impl IntoElement,
    ) -> gpui_kit::Div {
        h_flex()
            .w_full()
            .gap_3()
            .items_center()
            .child(div().flex_1().min_w(zpx(160.)).child(name))
            .child(div().w(zpx(100.)).flex_none().child(status))
            .child(div().w(zpx(90.)).flex_none().child(duration))
            .child(div().w(zpx(170.)).flex_none().child(triggered))
    }

    /// One run in the list layout (Electron's table row): the job name, which shows or
    /// hides the run's error and output beneath, its status, duration and start time.
    fn render_run_list_row(
        &self,
        index: usize,
        run: &Run,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let selected = self.selected_run.as_deref() == Some(run.id.as_str());
        let toggle = run.id.clone();
        let name = self.job_name(&run.job_id).to_owned();
        let schedule_suffix = run
            .schedule_id
            .as_deref()
            .and_then(|id| self.schedule_name(id))
            .map(|schedule| format!(" (via {schedule})"))
            .unwrap_or_default();
        let display_name = format!("{name}{schedule_suffix}");
        let mut row = v_flex()
            .debug_selector(move || format!("automation-run-list-row-{index}"))
            .gap_1()
            .py_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(Self::run_list_columns(
                Button::new(("automation-run-list-toggle", index))
                    .ghost()
                    .icon(if selected {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .label(display_name)
                    .tooltip(if selected {
                        format!("Collapse details for {name}")
                    } else {
                        format!("Expand details for {name}")
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_output(&toggle, cx))),
                div()
                    .text_color(Self::status_color(run.status, cx))
                    .child(status_label(run.status)),
                div().child(run_duration(run).unwrap_or_else(|| "—".into())),
                div()
                    .text_color(cx.theme().muted_foreground)
                    .child(local_time(run.started_at)),
            ));
        if selected {
            if let Some(error) = &run.error {
                row = row.child(
                    div()
                        .whitespace_normal()
                        .text_color(cx.theme().danger)
                        .child(error.clone()),
                );
            }
            row = row.child(self.render_run_output(run, cx));
        }
        row
    }

    fn render_history(&self, cx: &mut Context<Self>) -> AnyElement {
        let total_runs = self.snapshot.runs.len();
        let count_for = |status: RunStatus| {
            self.snapshot
                .runs
                .iter()
                .filter(|run| run.status == status)
                .count()
        };
        let status_counts = [
            (RunStatus::Pending, "Pending", count_for(RunStatus::Pending)),
            (RunStatus::Running, "Running", count_for(RunStatus::Running)),
            (
                RunStatus::Completed,
                "Completed",
                count_for(RunStatus::Completed),
            ),
            (RunStatus::Failed, "Failed", count_for(RunStatus::Failed)),
            (
                RunStatus::Cancelled,
                "Cancelled",
                count_for(RunStatus::Cancelled),
            ),
        ];
        let active_status = self.status_filter;
        let view_status = cx.entity().downgrade();
        let active_label = match active_status {
            None => format!("Status: All ({total_runs})"),
            Some(status) => {
                let name = status_counts
                    .iter()
                    .find(|(s, _, _)| *s == status)
                    .map(|(_, label, _)| *label)
                    .unwrap_or("Status");
                format!("Status: {name} ({})", count_for(status))
            }
        };
        let status_dropdown = Button::new("automation-run-status-filter")
            .label(active_label)
            .dropdown_menu(move |mut menu, _, _| {
                let view = view_status.clone();
                menu = menu.item(
                    PopupMenuItem::new(format!("All ({total_runs})"))
                        .checked(active_status.is_none())
                        .on_click(move |_, _, cx| {
                            let _ = view.update(cx, |this, cx| {
                                this.status_filter = None;
                                cx.notify();
                            });
                        }),
                );
                for (status, label, count) in status_counts {
                    let view = view_status.clone();
                    menu = menu.item(
                        PopupMenuItem::new(format!("{label} ({count})"))
                            .checked(active_status == Some(status))
                            .on_click(move |_, _, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.status_filter = Some(status);
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            });
        let status_bar = h_flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .debug_selector(|| "automation-run-filter-bar".into())
            .child(status_dropdown);
        let runs: Vec<Run> = self
            .snapshot
            .runs
            .iter()
            .filter(|run| {
                self.status_filter.is_none_or(|status| run.status == status)
                    && (self.matches(self.job_name(&run.job_id), cx)
                        || self.matches(status_label(run.status), cx))
            })
            .cloned()
            .collect();
        let view = self.run_view(cx);
        // `RunList`'s header actions; the server keeps active runs.
        let mut list = v_flex().gap_3().child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .items_center()
                .child(self.render_view_toggle(cx))
                .child(status_bar)
                .child(
                    Button::new("automation-runs-cleanup")
                        .label("Cleanup old runs (7+ days)")
                        .disabled(self.locked() || self.cleanup_confirm)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.cleanup_confirm = true;
                            this.deletion = None;
                            this.run_target = None;
                            cx.notify();
                        })),
                ),
        );
        if runs.is_empty() {
            list = list.child(div().child(if self.snapshot.runs.is_empty() {
                "No runs yet."
            } else {
                "No runs match the filter."
            }));
        }
        let shown = runs.iter().enumerate();
        match view {
            ViewMode::Card => {
                for (index, run) in shown {
                    list = list.child(self.render_run_card(index, run, cx));
                }
            }
            ViewMode::List => {
                let mut table = v_flex()
                    .debug_selector(|| "automation-run-list".into())
                    .gap_1();
                if !runs.is_empty() {
                    table = table.child(Self::render_run_list_header(cx));
                }
                for (index, run) in shown {
                    table = table.child(self.render_run_list_row(index, run, cx));
                }
                list = list.child(table);
            }
        }
        list.into_any_element()
    }
}

/// The run's duration in seconds, when the server recorded one.
pub(super) fn run_duration(run: &Run) -> Option<String> {
    run.extra
        .get("duration")
        .and_then(Value::as_f64)
        .map(|ms| format!("{:.1} s", ms / 1000.0))
}

impl Render for AutomationView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = if let Some(form) = &self.form {
            self.render_form(form, cx)
        } else if !self.snapshot.loaded {
            div()
                .whitespace_normal()
                .child(if self.handle.is_none() {
                    "Automation has not started."
                } else if self.snapshot.connection_error.is_some() {
                    "Jobs appear when the automation backend is reachable. Buddy keeps trying."
                } else {
                    "Loading jobs, schedules and runs…"
                })
                .into_any_element()
        } else {
            match self.pane {
                Pane::Jobs => self.render_jobs(cx),
                Pane::Schedules => self.render_schedules(cx),
                Pane::History => self.render_history(cx),
            }
        };
        let empty_schedules = self.pane == Pane::Schedules
            && self.snapshot.loaded
            && self.snapshot.schedules.is_empty();
        let filter = (self.form.is_none()
            && (!empty_schedules || !self.filter.read(cx).value().is_empty()))
        .then(|| {
            Self::labeled(
                "Filter",
                div().max_w(zpx(420.)).child(Input::new(&self.filter)),
            )
        });
        v_flex()
            .id("automation-view")
            .size_full()
            .overflow_y_scroll()
            .px(zpx(20.))
            .py(zpx(16.))
            .gap(zpx(12.))
            .children((!self.forecast_page()).then(|| self.render_header(cx)))
            .child(self.render_status(cx))
            .children(self.render_confirmations(cx))
            .children(filter)
            .child(content)
    }
}
