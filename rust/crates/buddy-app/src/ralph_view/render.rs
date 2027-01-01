//! Dashboard, launch form and run detail.
use buddy_core::ralph::launch::Script;
use buddy_core::ralph::progress::{Phase, Stats};
use buddy_core::ralph::store::{Run, RunState};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, Textarea};
use gpui_kit::component::select::Select;
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, Hsla, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, SharedString, StatefulInteractiveElement, Styled, Window, div,
};

use super::form::{Form, script_name};
use super::{Page, RalphView};
use crate::shell::sidebar;
use crate::theme::BuddyPalette;
use crate::zoom::zpx;
use gpui_kit::FontWeight;
use gpui_kit::component::Icon;

/// Log lines kept and shown in the detail view; the file keeps everything.
const SHOWN_LINES: usize = 5000;
/// Maximum finished runs shown in the sidebar's Recent section.
const MAX_SIDEBAR_RECENT_RUNS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LogLineKind {
    Plain,
    Header,
    Separator,
    Stats,
    Command,
    Error,
}

fn classify_log_line(line: &str) -> LogLineKind {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return LogLineKind::Plain;
    }
    if trimmed.len() >= 6
        && (trimmed
            .chars()
            .all(|c| c == '=' || c == '-' || c == '─' || c == '━'))
    {
        return LogLineKind::Separator;
    }
    if trimmed.starts_with("===")
        || trimmed.starts_with("---")
        || trimmed.starts_with("## ")
        || trimmed.starts_with("[Phase")
        || trimmed.starts_with("Cycle ")
        || trimmed.starts_with("Iteration ")
    {
        return LogLineKind::Header;
    }
    if trimmed.starts_with("$ ") || trimmed.starts_with("> ") || trimmed.starts_with("PS> ") {
        return LogLineKind::Command;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("error:")
        || lower.starts_with("[stderr]")
        || lower.contains("failed:")
        || trimmed.starts_with("✖")
        || trimmed.starts_with("❌")
    {
        return LogLineKind::Error;
    }
    if trimmed.starts_with("Stats:")
        || trimmed.starts_with("Cost:")
        || trimmed.starts_with("Total ")
        || trimmed.starts_with("Exit code")
        || trimmed.starts_with("[Buddy]")
    {
        return LogLineKind::Stats;
    }
    LogLineKind::Plain
}

pub(super) const BUILT_IN: [(&str, &str); 3] = [
    (
        "Ralph Loop",
        "Full loop: work iterations, then a pull request taken through review.",
    ),
    (
        "Ralph PR",
        "Take an existing pull request through CI and review comments.",
    ),
    (
        "Ralph Issues",
        "Scan the repository and file GitHub issues for what it finds.",
    ),
];

pub(super) fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Initializing => "Initializing",
        Phase::Iterating => "Iterating",
        Phase::Scanning => "Scanning",
        Phase::PrHandoff => "Opening the pull request",
        Phase::PrResolving => "Resolving review",
    }
}

/// `45s`, `3m 05s` or `2h 07m`.
pub(super) fn duration(milliseconds: i64) -> String {
    let seconds = (milliseconds / 1000).max(0);
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

pub(super) fn local_time(milliseconds: i64) -> String {
    jiff::Timestamp::from_millisecond(milliseconds)
        .map(|time| {
            time.to_zoned_datetime(jiff::tz::TimeZone::system())
                .strftime("%Y-%m-%d %H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|_| "Unknown time".into())
}

/// Relative elapsed label for finished sidebar runs (`just now`, `5m ago`, `2h ago`, `3d ago`).
pub(super) fn time_ago(epoch_ms: i64, now_ms: i64) -> String {
    let mins = (now_ms - epoch_ms).max(0) / 60_000;
    if mins < 1 {
        "just now".into()
    } else if mins < 60 {
        format!("{mins}m ago")
    } else if mins < 24 * 60 {
        format!("{}h ago", mins / 60)
    } else {
        format!("{}d ago", mins / (24 * 60))
    }
}

/// Distinct per-status icon matching Electron's Ralph sidebar, loop card, and detail header.
pub(super) fn state_icon(state: RunState) -> IconName {
    match state {
        RunState::Starting => IconName::Clock,
        RunState::Running | RunState::Stopping => IconName::LoaderCircle,
        RunState::Completed => IconName::CircleCheck,
        RunState::Failed => IconName::CircleX,
        RunState::Stopped | RunState::Interrupted => IconName::TriangleAlert,
    }
}

/// Partitions runs into Active and Recent lists for the sidebar, capping Recent at 10.
pub(super) fn partition_sidebar_runs(runs: &[Run]) -> (Vec<&Run>, Vec<&Run>) {
    let mut active = Vec::new();
    let mut recent = Vec::new();
    for run in runs {
        if run.state.is_active() {
            active.push(run);
        } else if recent.len() < MAX_SIDEBAR_RECENT_RUNS {
            recent.push(run);
        }
    }
    (active, recent)
}

/// Compact subtitle for a sidebar run row: iteration count or phase for active runs,
/// relative completion time for recent runs.
pub(super) fn sidebar_run_subtitle(run: &Run, now_ms: i64) -> String {
    if run.state.is_active() {
        let launch = &run.request.launch;
        if launch.script.uses_iterations()
            && launch.iterations > 0
            && let Some(iteration) = run.status.as_ref().and_then(|s| s.progress.iteration)
        {
            return format!("{iteration}/{}", launch.iterations);
        }
        return run
            .status
            .as_ref()
            .map(|status| phase_label(status.progress.phase).to_owned())
            .unwrap_or_else(|| run.state.label().to_owned());
    }
    let finished = run
        .status
        .as_ref()
        .and_then(|status| status.finished_at.or(Some(status.updated_at)))
        .unwrap_or(run.request.created_at);
    time_ago(finished, now_ms)
}

/// Iteration progress `(current, total, percent)` for runs whose script uses iterations.
pub(super) fn iteration_progress(run: &Run) -> Option<(u32, u32, u8)> {
    let launch = &run.request.launch;
    if !launch.script.uses_iterations() || launch.iterations == 0 {
        return None;
    }
    let observed = run
        .status
        .as_ref()
        .and_then(|status| status.progress.iteration);
    if !run.state.is_active() && observed.is_none() {
        return None;
    }
    let total = launch.iterations;
    let current = observed.unwrap_or(0).min(total);
    let pct = ((u64::from(current) * 100 + u64::from(total) / 2) / u64::from(total)).min(100) as u8;
    Some((current, total, pct))
}

/// Cycle progress `(current, total, percent)` for multi-cycle runs (`cycles > 1`).
pub(super) fn cycle_progress(run: &Run) -> Option<(u32, u32, u8)> {
    let total = run.request.plan.cycles;
    if total <= 1 {
        return None;
    }
    let current = run
        .status
        .as_ref()
        .map_or(0, |status| status.cycle)
        .min(total);
    let pct = ((u64::from(current) * 100 + u64::from(total) / 2) / u64::from(total)).min(100) as u8;
    Some((current, total, pct))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct StatTile {
    pub value: String,
    pub label: String,
    pub wide: bool,
}

/// Structured 7-tile stats grid matching Electron's `RalphRunDetailPanel.tsx`:
/// Scans, Issues Created, Checks, Agent Turns, Reviews, Copilot PRs, and Total Cost / Premium.
pub(super) fn stat_tiles(stats: &Stats) -> Vec<StatTile> {
    let mut tiles = Vec::new();
    for (count, label) in [
        (stats.scan_iterations, "Scans"),
        (stats.issues_created, "Issues Created"),
        (stats.checks, "Checks"),
        (stats.agent_turns, "Agent Turns"),
        (stats.reviews, "Reviews"),
        (stats.copilot_prs, "Copilot PRs"),
    ] {
        if count > 0 {
            tiles.push(StatTile {
                value: count.to_string(),
                label: label.into(),
                wide: false,
            });
        }
    }
    match (&stats.total_cost, stats.total_premium) {
        (Some(cost), Some(premium)) => tiles.push(StatTile {
            value: cost.clone(),
            label: format!("{premium} premium"),
            wide: true,
        }),
        (Some(cost), None) => tiles.push(StatTile {
            value: cost.clone(),
            label: "Total Cost".into(),
            wide: true,
        }),
        (None, Some(premium)) if premium > 0 => tiles.push(StatTile {
            value: premium.to_string(),
            label: "Premium".into(),
            wide: true,
        }),
        _ => {}
    }
    tiles
}

/// Counters worth showing; zeros are left out.
#[cfg(test)]
pub(super) fn stats(stats: &Stats) -> Vec<String> {
    let mut parts = vec![];
    for (count, label) in [
        (stats.scan_iterations, "scans"),
        (stats.issues_created, "issues created"),
        (stats.checks, "checks"),
        (stats.agent_turns, "agent reviews"),
        (stats.reviews, "review rounds"),
        (stats.copilot_prs, "Copilot reviews"),
    ] {
        if count > 0 {
            parts.push(format!("{count} {label}"));
        }
    }
    if let Some(cost) = &stats.total_cost {
        parts.push(match stats.total_premium {
            Some(premium) => format!("{cost} ({premium} premium requests)"),
            None => cost.clone(),
        });
    }
    parts
}

/// `repo · Ralph PR #42`.
pub(super) fn title(run: &Run, templates: &[buddy_core::ralph::scripts::Template]) -> String {
    let launch = &run.request.launch;
    let repository = if launch.repository.as_os_str().is_empty() {
        launch
            .github_binding
            .as_ref()
            .map(|binding| binding.display_slug.clone())
            .unwrap_or_default()
    } else {
        launch
            .repository
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| launch.repository.display().to_string())
    };
    let number = launch
        .pr_number
        .filter(|_| launch.script == Script::Pr)
        .map(|number| format!(" #{number}"))
        .unwrap_or_default();
    format!(
        "{repository} · {}{number}",
        script_name(&launch.script, templates)
    )
}

/// What the run is doing now, for example `Iterating · iteration 2 of 3 · cycle 1 of 2`.
pub(super) fn progress(run: &Run) -> String {
    let launch = &run.request.launch;
    let mut parts = vec![];
    if matches!(run.state, RunState::Running | RunState::Stopping)
        && let Some(status) = &run.status
    {
        parts.push(phase_label(status.progress.phase).to_owned());
        if let Some(iteration) = status.progress.iteration {
            parts.push(if launch.script.uses_iterations() {
                format!("iteration {iteration} of {}", launch.iterations)
            } else {
                format!("iteration {iteration}")
            });
        }
        if run.request.plan.cycles > 1 {
            parts.push(format!(
                "cycle {} of {}",
                status.cycle, run.request.plan.cycles
            ));
        }
    }
    let started = run
        .status
        .as_ref()
        .map_or(run.request.created_at, |status| status.started_at);
    let ended = run
        .status
        .as_ref()
        .and_then(|status| status.finished_at)
        .unwrap_or_else(buddy_core::ralph::store::now_ms);
    if run.state != RunState::Interrupted {
        parts.push(duration(ended - started));
    }
    parts.join(" · ")
}

fn state_color(state: RunState, cx: &App) -> Hsla {
    let theme = cx.theme();
    match state {
        RunState::Starting | RunState::Running => theme.info,
        RunState::Stopping | RunState::Stopped | RunState::Interrupted => theme.warning,
        RunState::Completed => theme.success,
        RunState::Failed => theme.danger,
    }
}

fn labeled(label: impl Into<SharedString>, field: impl IntoElement) -> gpui_kit::Div {
    v_flex()
        .gap_1()
        .child(div().child(label.into()))
        .child(field)
}

fn muted(text: impl Into<SharedString>, cx: &App) -> gpui_kit::Div {
    div()
        .whitespace_normal()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

fn render_progress_bar(
    selector: String,
    label: Option<&str>,
    current: u32,
    total: u32,
    pct: u8,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let mut row = h_flex()
        .items_center()
        .gap_2()
        .w_full()
        .debug_selector(move || selector.clone());
    if let Some(label) = label {
        row = row.child(
            div()
                .text_size(zpx(12.))
                .text_color(theme.muted_foreground)
                .flex_shrink_0()
                .child(label.to_owned()),
        );
    }
    row.child(
        div()
            .flex_1()
            .h(zpx(8.))
            .rounded_full()
            .overflow_hidden()
            .bg(theme.background)
            .border_1()
            .border_color(theme.border)
            .child(
                div()
                    .h_full()
                    .w(gpui_kit::relative(f32::from(pct) / 100.0))
                    .rounded_full()
                    .bg(theme.primary),
            ),
    )
    .child(
        div()
            .text_size(zpx(11.))
            .font_family(theme.mono_font_family.clone())
            .text_color(theme.muted_foreground)
            .flex_shrink_0()
            .child(format!("{current}/{total}")),
    )
    .into_any_element()
}

fn render_stats_grid(tiles: &[StatTile], cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mut grid = h_flex()
        .flex_wrap()
        .gap_2()
        .debug_selector(|| "ralph-stats-grid".into());
    for (index, tile) in tiles.iter().enumerate() {
        grid = grid.child(
            v_flex()
                .debug_selector(move || format!("ralph-stat-tile-{index}"))
                .min_w(zpx(if tile.wide { 138. } else { 96. }))
                .px(zpx(10.))
                .py(zpx(6.))
                .rounded_md()
                .border_1()
                .border_color(theme.border)
                .bg(theme.background)
                .child(
                    div()
                        .text_size(zpx(14.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(tile.value.clone()),
                )
                .child(
                    div()
                        .text_size(zpx(11.))
                        .text_color(theme.muted_foreground)
                        .child(tile.label.clone()),
                ),
        );
    }
    grid.into_any_element()
}

fn sidebar_run_subheader(selector: &'static str, label: &'static str, cx: &App) -> gpui_kit::Div {
    div()
        .debug_selector(move || selector.into())
        .pl(zpx(22.))
        .pt(zpx(5.))
        .pb(zpx(2.))
        .text_size(zpx(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(cx.theme().muted_foreground)
        .child(label)
}

impl RalphView {
    fn script_description(&self, script: &Script) -> String {
        match script {
            Script::Ralph => BUILT_IN[0].1.into(),
            Script::Pr => BUILT_IN[1].1.into(),
            Script::Issues => BUILT_IN[2].1.into(),
            Script::Template(file) => self
                .templates
                .iter()
                .find(|template| &template.file == file)
                .map(|template| format!("{}.", template.description))
                .unwrap_or_default(),
        }
    }

    pub(super) fn new_form(
        &mut self,
        script: Script,
        previous: Option<&buddy_core::ralph::launch::Launch>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(catalog) = self.catalog.clone() else {
            self.error = Some(
                self.catalog_error
                    .clone()
                    .unwrap_or_else(|| "The Ralph scripts are still loading.".into()),
            );
            cx.notify();
            return;
        };
        let repository = self.last_repository();
        let mut templates = self.templates.clone();
        if let (Script::Template(file), Some(scripts_root)) = (&script, &self.scripts_root)
            && !repository.trim().is_empty()
            && let Some(resolved) = buddy_core::ralph::scripts::Scripts::at(scripts_root.clone())
                .template_for_repository(Some(std::path::Path::new(&repository)), file)
        {
            if let Some(existing) = templates.iter_mut().find(|item| item.file == *file) {
                *existing = resolved;
            } else {
                templates.push(resolved);
            }
        }
        let form = Form::new(
            script, previous, repository, &catalog, &templates, window, cx,
        );
        self.open_launch(form, cx);
    }

    pub(crate) fn set_pane_width(&mut self, width: f32) {
        // 20px gutters, 320px minimum card width and a 10px gap.
        self.script_columns = ((width - 30.) / 330.).max(1.) as u16;
    }

    fn scripts(&self) -> impl Iterator<Item = Script> + '_ {
        [Script::Ralph, Script::Pr, Script::Issues]
            .into_iter()
            .chain(
                self.templates
                    .iter()
                    .map(|t| Script::Template(t.file.clone())),
            )
    }

    pub(super) fn select_sidebar_script(
        &mut self,
        script: Script,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        crate::view_activity::record(cx);
        if self.form.as_ref().is_some_and(|form| form.script == script) {
            self.page = Page::Launch;
            self.error = None;
            self.notice = None;
            cx.notify();
            return;
        }
        if let Some(index) = self.drafts.iter().position(|draft| draft.script == script) {
            let saved = self.drafts.swap_remove(index);
            self.open_launch(saved, cx);
            return;
        }
        self.new_form(script, None, window, cx);
    }

    pub(crate) fn sidebar(&self, cx: &mut Context<Self>) -> AnyElement {
        let dashboard = sidebar::row(
            "ralph-dashboard",
            IconName::LayoutGrid,
            "Dashboard",
            matches!(self.page, Page::Dashboard),
            true,
            cx,
        )
        .disabled(self.busy)
        .on_click(cx.listener(|this, _, _, cx| {
            crate::view_activity::record(cx);
            this.open_dashboard(cx)
        }));
        let mut tree = sidebar::tree().child(dashboard);
        let active = self.runs.iter().filter(|run| run.state.is_active()).count();
        for (index, (label, icon, count)) in [
            ("Core Scripts", IconName::SquareTerminal, 0),
            ("Templates", IconName::FileText, self.templates.len()),
            ("Runs", IconName::Activity, active),
        ]
        .into_iter()
        .enumerate()
        {
            let open = self.expanded[index];
            let group = Button::new(("ralph-group", index))
                .ghost()
                .compact()
                .w_full()
                .h(zpx(28.))
                .px(zpx(2.))
                .flex_shrink_0()
                .accessibility_label(label)
                .child(
                    h_flex()
                        .flex_1()
                        .gap(zpx(4.))
                        .child(
                            Icon::new(if open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .size(zpx(12.)),
                        )
                        .child(Icon::new(icon).size(zpx(15.)))
                        .child(div().flex_1().text_size(zpx(13.)).child(label))
                        .children((count > 0).then(|| {
                            div()
                                .rounded(zpx(9.))
                                .px(zpx(5.))
                                .text_size(zpx(11.))
                                .bg(cx.theme().primary)
                                .text_color(cx.theme().primary_foreground)
                                .child(count.to_string())
                        })),
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.expanded[index] = !open;
                    cx.notify()
                }));
            tree = tree.child(group);
            if !open {
                continue;
            }
            if index == 2 {
                let (active_runs, recent_runs) = partition_sidebar_runs(&self.runs);
                if active_runs.is_empty() && recent_runs.is_empty() {
                    tree = tree.child(muted("No runs yet", cx).pl(zpx(24.)));
                } else {
                    let now_ms = buddy_core::ralph::store::now_ms();
                    let detail = self.detail_id();
                    for (selector, heading, runs, id_offset) in [
                        ("ralph-sidebar-active", "ACTIVE", active_runs, 0usize),
                        ("ralph-sidebar-recent", "RECENT", recent_runs, 1000usize),
                    ] {
                        if runs.is_empty() {
                            continue;
                        }
                        tree = tree.child(sidebar_run_subheader(selector, heading, cx));
                        for (i, run) in runs.into_iter().enumerate() {
                            let id = run.request.id.clone();
                            let selected = detail.as_ref() == Some(&id);
                            let label = title(run, &self.templates);
                            let subtitle = sidebar_run_subtitle(run, now_ms);
                            let icon_color = if selected {
                                cx.theme().primary_foreground
                            } else {
                                state_color(run.state, cx)
                            };
                            let subtitle_color = if selected {
                                cx.theme().primary_foreground.opacity(0.85)
                            } else {
                                cx.theme().muted_foreground
                            };
                            let row_selector = format!("ralph-sidebar-run-{id}");
                            let row = Button::new(("ralph-nav-run", id_offset + i))
                                .ghost()
                                .compact()
                                .w_full()
                                .flex_shrink_0()
                                .h(zpx(28.))
                                .px(zpx(4.))
                                .rounded_none()
                                .selected(selected)
                                .accessibility_label(format!("{label} ({subtitle})"))
                                .tooltip(format!("{} — {}", run.state.label(), label))
                                .when(selected, |s| {
                                    s.bg(cx.theme().primary)
                                        .text_color(cx.theme().primary_foreground)
                                })
                                .child(
                                    h_flex()
                                        .debug_selector(move || row_selector.clone())
                                        .flex_1()
                                        .min_w_0()
                                        .pl(zpx(18.))
                                        .pr(zpx(4.))
                                        .gap(zpx(6.))
                                        .items_center()
                                        .child(
                                            Icon::new(state_icon(run.state))
                                                .size(zpx(13.))
                                                .flex_shrink_0()
                                                .text_color(icon_color),
                                        )
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .truncate()
                                                .text_size(zpx(12.))
                                                .child(label),
                                        )
                                        .child(
                                            div()
                                                .flex_shrink_0()
                                                .text_size(zpx(11.))
                                                .text_color(subtitle_color)
                                                .child(subtitle),
                                        ),
                                )
                                .disabled(self.busy)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    crate::view_activity::record(cx);
                                    this.open_detail(id.clone(), cx)
                                }));
                            tree = tree.child(row);
                        }
                    }
                }
            } else {
                for (i, script) in self
                    .scripts()
                    .enumerate()
                    .filter(|(_, s)| matches!(s, Script::Template(_)) == (index == 1))
                {
                    let selected = matches!(self.page, Page::Launch)
                        && self.form.as_ref().is_some_and(|form| form.script == script);
                    let item = sidebar::row(
                        ("ralph-nav-script", i),
                        if index == 0 {
                            IconName::Play
                        } else {
                            IconName::FileText
                        },
                        &script_name(&script, &self.templates),
                        selected,
                        true,
                        cx,
                    )
                    .h(zpx(24.))
                    .disabled(self.busy || self.catalog.is_none())
                    .tooltip(self.script_description(&script))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_sidebar_script(script.clone(), window, cx)
                    }));
                    tree = tree.child(div().pl(zpx(12.)).child(item));
                }
            }
        }
        sidebar::panel("Ralph Loops", cx)
            .child(tree)
            .into_any_element()
    }

    fn render_header(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut buttons = h_flex().flex_wrap().gap_2();
        match self.page {
            Page::Dashboard => {
                buttons = buttons
                    .child(
                        Button::new("ralph-refresh")
                            .compact()
                            .h(zpx(24.))
                            .icon(IconName::RefreshCw)
                            .accessibility_label("Refresh")
                            .tooltip("Refresh")
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        Button::new("ralph-new")
                            .primary()
                            .compact()
                            .h(zpx(24.))
                            .rounded(crate::zoom::scaled(cx, 4.))
                            .icon(IconName::Plus)
                            .label("New Loop")
                            .accessibility_label("New loop")
                            .disabled(self.catalog.is_none() || self.busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.new_form(Script::Ralph, None, window, cx)
                            })),
                    );
            }
            Page::Launch | Page::Detail(_) => {
                let from_detail = matches!(self.page, Page::Detail(_));
                buttons = buttons.child(
                    Button::new("ralph-back")
                        .label("All loops")
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if from_detail {
                                crate::view_activity::record(cx);
                            }
                            this.open_dashboard(cx);
                        })),
                );
            }
        }
        h_flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .debug_selector(|| "ralph-header".into())
            .justify_between()
            .px(zpx(20.))
            .pt(zpx(16.))
            .pb(zpx(12.))
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_size(zpx(16.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Ralph Loops"),
            )
            .child(buttons)
            .into_any_element()
    }

    fn render_messages(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut messages = v_flex().gap_2();
        if let Some(notice) = &self.notice {
            messages = messages.child(div().whitespace_normal().child(notice.clone()));
        }
        if let Some(error) = &self.error {
            messages = messages.child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .debug_selector(|| "ralph-error".into())
                    .child(error.clone()),
            );
        }
        messages.into_any_element()
    }

    fn render_scripts(&self, cx: &mut Context<Self>) -> AnyElement {
        let palette = *BuddyPalette::global(cx);
        let mut list = v_flex()
            .gap(zpx(10.))
            .debug_selector(|| "ralph-scripts".into())
            .child(
                div()
                    .text_size(zpx(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .child(format!(
                        "AVAILABLE SCRIPTS ({})",
                        BUILT_IN.len() + self.templates.len()
                    )),
            );
        if self.catalog.is_none() {
            list = list.child(muted("Loading scripts…", cx));
        }
        let mut grid = div().grid().grid_cols(self.script_columns).gap(zpx(10.));
        for (index, script) in self.scripts().enumerate() {
            let name = script_name(&script, &self.templates);
            let filename = match &script {
                Script::Template(file) => file.clone(),
                _ => script.relative_path().trim_end_matches(".ps1").to_string(),
            };
            let card = v_flex()
                .flex_1()
                .min_w_0()
                .gap(zpx(6.))
                .child(
                    h_flex()
                        .gap(zpx(8.))
                        .text_size(zpx(13.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(
                            Icon::new(IconName::FileText)
                                .size(zpx(16.))
                                .text_color(cx.theme().primary),
                        )
                        .child(name.clone()),
                )
                .child(
                    div()
                        .text_size(zpx(12.))
                        .line_height(zpx(17.))
                        .text_color(palette.text_secondary)
                        .whitespace_normal()
                        .child(self.script_description(&script)),
                )
                .child(
                    h_flex()
                        .justify_between()
                        .text_color(palette.text_muted)
                        .child(
                            div()
                                .font_family(cx.theme().mono_font_family.clone())
                                .text_size(zpx(11.))
                                .truncate()
                                .child(filename),
                        )
                        .child(Icon::new(IconName::Play).size(zpx(12.))),
                );
            grid = grid.child(
                Button::new(("ralph-script", index))
                    .accessibility_label(name)
                    .w_full()
                    .h_auto()
                    .min_h(zpx(90.))
                    .p(zpx(12.))
                    .bg(cx.theme().secondary)
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded(crate::zoom::scaled(cx, 6.))
                    .child(card)
                    .disabled(self.catalog.is_none() || self.busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_sidebar_script(script.clone(), window, cx)
                    })),
            );
        }
        list.child(grid).into_any_element()
    }

    fn render_run_row(&self, index: usize, run: &Run, cx: &mut Context<Self>) -> AnyElement {
        let id = run.request.id.clone();
        let (open, act) = (id.clone(), id.clone());
        let mut buttons = h_flex().flex_wrap().gap_2().child(
            Button::new(("ralph-open", index))
                .label("Open")
                .on_click(cx.listener(move |this, _, _, cx| {
                    crate::view_activity::record(cx);
                    this.open_detail(open.clone(), cx);
                })),
        );
        if run.state.is_active() {
            buttons = buttons.child(
                Button::new(("ralph-row-stop", index))
                    .label(if run.state == RunState::Stopping {
                        "Stopping…"
                    } else {
                        "Stop"
                    })
                    .disabled(self.stopping || run.state == RunState::Stopping)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        // Stop is confirmed on the run's own page, next to its log.
                        this.open_detail(act.clone(), cx);
                        this.stop_confirm = Some(act.clone());
                    })),
            );
        } else {
            buttons = buttons.child(
                Button::new(("ralph-row-retry", index))
                    .label("Retry")
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| this.retry(act.clone(), cx))),
            );
        }
        let launch = &run.request.launch;
        let now_ms = buddy_core::ralph::store::now_ms();
        let meta = if run.state.is_active() {
            format!(
                "{} · {} · {}",
                if launch.model.is_empty() {
                    "default model"
                } else {
                    &launch.model
                },
                branch(run),
                progress(run)
            )
        } else {
            format!(
                "{} · {} · {} · {}",
                if launch.model.is_empty() {
                    "default model"
                } else {
                    &launch.model
                },
                branch(run),
                progress(run),
                sidebar_run_subtitle(run, now_ms)
            )
        };
        let status_color = state_color(run.state, cx);
        let mut row = v_flex()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .debug_selector(move || format!("ralph-run-{index}"))
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title(run, &self.templates)),
                    )
                    .child(
                        h_flex()
                            .items_center()
                            .gap_1()
                            .text_size(zpx(12.))
                            .text_color(status_color)
                            .child(
                                Icon::new(state_icon(run.state))
                                    .size(zpx(13.))
                                    .text_color(status_color),
                            )
                            .child(run.state.label()),
                    ),
            )
            .child(muted(meta, cx));
        if run.state.is_active()
            && let Some((current, total, pct)) = iteration_progress(run)
        {
            row = row.child(render_progress_bar(
                format!("ralph-card-progress-{index}"),
                None,
                current,
                total,
                pct,
                cx,
            ));
        }
        if let Some(error) = run.error() {
            row = row.child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .child(error),
            );
        }
        row.child(buttons).into_any_element()
    }

    fn render_dashboard(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = v_flex().gap_4().child(self.render_scripts(cx));
        if !self.loaded {
            return body.child(muted("Loading loops…", cx)).into_any_element();
        }
        let (active, recent): (Vec<&Run>, Vec<&Run>) =
            self.runs.iter().partition(|run| run.state.is_active());
        for (heading, runs, offset) in [("Active", active, 0), ("Recent", recent, 1000)] {
            if runs.is_empty() {
                continue;
            }
            let mut section = v_flex()
                .gap_3()
                .debug_selector(move || format!("ralph-{}", heading.to_lowercase()))
                .child(div().text_lg().child(format!("{heading} ({})", runs.len())));
            // Every retained run (the store keeps the newest 100 finished ones), so each
            // can be opened, retried or stopped.
            for (index, run) in runs.into_iter().enumerate() {
                section = section.child(self.render_run_row(offset + index, run, cx));
            }
            body = body.child(section);
        }
        body.into_any_element()
    }

    /// An on/off option, shown and announced as a checkbox.
    fn option(
        id: &'static str,
        label: &'static str,
        on: bool,
        disabled: bool,
        cx: &mut Context<Self>,
        set: impl Fn(&mut Form, bool) + 'static,
    ) -> Checkbox {
        let view = cx.entity().downgrade();
        Checkbox::new(id)
            .label(label)
            .checked(on)
            .disabled(disabled)
            .on_click(move |checked, _, cx| {
                let checked = *checked;
                let _ = view.update(cx, |this, cx| {
                    if let Some(form) = &mut this.form {
                        set(form, checked);
                    }
                    cx.notify();
                });
            })
    }

    /// Electron's launch accepts work-until, skip-review, no-PR and no-audio options its
    /// form never shows; native puts them behind this disclosure so they can be set.
    fn render_advanced(&self, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy;
        let open = form.advanced;
        let mut section = v_flex()
            .gap_2()
            .debug_selector(|| "ralph-advanced".into())
            .child(
                h_flex().child(
                    Button::new("ralph-advanced-toggle")
                        .ghost()
                        .icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .label("Advanced options")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(form) = &mut this.form {
                                form.advanced = !form.advanced;
                            }
                            cx.notify();
                        })),
                ),
            );
        if !open {
            return section.into_any_element();
        }
        section = section.child(div().w(zpx(200.)).child(labeled(
            "Work until (optional)",
            Input::new(&form.fields["work_until"]).disabled(busy),
        )));
        let mut options = v_flex().gap_2();
        if form.offers_skip_review() {
            options = options.child(Self::option(
                "ralph-skip-review",
                "Skip review: request no Copilot review (chosen review agents still run)",
                form.skip_review,
                busy,
                cx,
                |form, on| form.skip_review = on,
            ));
        }
        if form.offers_no_pr() {
            options = options.child(Self::option(
                "ralph-no-pr",
                "No pull request: work on the branch only, with no Ralph PR handoff",
                form.no_pr,
                busy,
                cx,
                |form, on| form.no_pr = on,
            ));
        }
        options = options.child(Self::option(
            "ralph-announce",
            "Announce: run without -NoAudio. The loop needs the repository's assets/ralph-loop/<repo>.mp3, or edge-tts to write it there, and stops without either",
            form.announce,
            busy,
            cx,
            |form, on| form.announce = on,
        ));
        section.child(options).into_any_element()
    }

    fn render_form(&self, form: &Form, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.busy;
        let script = form.script.clone();
        let input = |name: &str| Input::new(&form.fields[name]).disabled(busy);
        let mut body = v_flex()
            .gap_3()
            .p_3()
            .border_1()
            .rounded_md()
            .border_color(cx.theme().border)
            .debug_selector(|| "ralph-form".into())
            // Launch stays reachable above the long fields.
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_3()
                    .debug_selector(|| "ralph-form-actions".into())
                    .child(div().text_lg().child(script_name(&script, &self.templates)))
                    .child(
                        Button::new("ralph-launch")
                            // Plain like Save elsewhere: Tesseract cannot read white on the
                            // light theme's primary blue, so installed qualification could not click it.
                            .label(if busy { "Launching…" } else { "Launch" })
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.launch(cx))),
                    )
                    .child(
                        Button::new("ralph-close")
                            .label("Close")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.close_launch(cx))),
                    ),
            )
            .child(muted(self.script_description(&script), cx))
            .children(form.github_binding.as_ref().map(|binding| {
                div()
                    .debug_selector(|| "ralph-github-binding".into())
                    .child(muted(
                        format!(
                            "Bound to GitHub repository: {} (runs in an isolated Buddy clone targeting only this repository).",
                            binding.display_slug
                        ),
                        cx,
                    ))
            }))
            .child(labeled(
                "Repository",
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w(zpx(240.)).child(input("repository")))
                    .child(
                        Button::new("ralph-browse")
                            .label("Browse…")
                            .disabled(busy)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.browse_folder(window, cx)),
                            ),
                    ),
            ))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_3()
                    // One row on the 1024 px Windows runner: 240 + 360 + 240 plus gaps.
                    .child(
                        div()
                            .debug_selector(|| "ralph-provider".into())
                            .w(zpx(240.))
                            .child(labeled("Provider", Select::new(&form.provider))),
                    )
                    .child(
                        // Wide enough for "Default (medium → claude-opus-4.6)" with Ubuntu's font.
                        div()
                            .w(zpx(360.))
                            .child(labeled("Model", Select::new(&form.model))),
                    )
                    .child(
                        div()
                            .debug_selector(|| "ralph-agent".into())
                            .w(zpx(240.))
                            .child(labeled("Work agent", Select::new(&form.agent))),
                    ),
            );
        let mut reviews = h_flex().flex_wrap().gap_2();
        for (index, (role, description)) in form.reviews.iter().enumerate() {
            let toggled = role.clone();
            reviews = reviews.child(
                Button::new(("ralph-review", index))
                    .label(role.clone())
                    .tooltip(description.clone())
                    .selected(form.selected.contains_key(role))
                    .toggled(form.selected.contains_key(role))
                    .disabled(busy)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if let Some(mut form) = this.form.take() {
                            form.toggle_review(&toggled, None, window, cx);
                            this.form = Some(form);
                        }
                        cx.notify();
                    })),
            );
        }
        // ralph-issues.ps1 opens no pull request, so it runs no review agents.
        let reviewed = script != Script::Issues;
        if reviewed {
            body = body.child(labeled("Review agents", reviews));
        }
        if reviewed && !form.selected.is_empty() {
            let mut models = h_flex().flex_wrap().gap_3();
            for (role, picker) in &form.selected {
                models = models.child(
                    div()
                        .w(zpx(280.))
                        .child(labeled(format!("{role} model"), Select::new(picker))),
                );
            }
            body = body.child(models);
        }
        let mut numbers = h_flex().flex_wrap().gap_3();
        if script.uses_iterations() {
            numbers = numbers.child(div().w(zpx(160.)).child(labeled(
                if script == Script::Issues {
                    "Scan iterations"
                } else {
                    "Work iterations"
                },
                input("iterations"),
            )));
        }
        if script.uses_cycles() {
            numbers = numbers.child(
                div()
                    .w(zpx(160.))
                    .child(labeled("Repeat cycles", input("cycles"))),
            );
        }
        if script == Script::Pr {
            numbers = numbers.child(
                div()
                    .w(zpx(160.))
                    .child(labeled("Pull request number", input("pr"))),
            );
        }
        if matches!(script, Script::Ralph | Script::Template(_)) {
            numbers = numbers.child(
                div()
                    .w(zpx(320.))
                    .child(labeled("Branch prefix (optional)", input("branch"))),
            );
        }
        if script == Script::Issues {
            numbers = numbers.child(
                div()
                    .w(zpx(320.))
                    .child(labeled("Issue labels", input("labels"))),
            );
        }
        body = body.child(numbers);
        if script != Script::Pr {
            body = body.child(labeled(
                "Prompt",
                div()
                    .debug_selector(|| "ralph-prompt".into())
                    .child(Textarea::new(&form.prompt).disabled(busy)),
            ));
        }
        let mut options = h_flex().flex_wrap().gap_2();
        if script == Script::Issues {
            options = options.child(Self::option(
                "ralph-dry-run",
                "Dry run: the agent is told not to file issues; the run stops if any appear",
                form.dry_run,
                busy,
                cx,
                |form, on| form.dry_run = on,
            ));
        } else if script.can_merge() {
            if script == Script::Pr {
                options = options.child(Self::option(
                    "ralph-auto-approve",
                    "Auto-approve & merge when clean (best-effort)",
                    form.auto_approve,
                    busy,
                    cx,
                    |form, on| form.auto_approve = on,
                ));
            }
            options = options.child(Self::option(
                "ralph-merge",
                "Merge the PR when it is clean and branch protection allows it",
                form.merge,
                busy,
                cx,
                |form, on| form.merge = on,
            ));
        }
        body = body.child(options).child(self.render_advanced(form, cx));
        if let Some(account) = &form.account {
            body = body.child(muted(
                format!("Runs on GitHub as {account}, the account the GitHub view showed."),
                cx,
            ));
        }
        body = body.child(muted(
            "The loop runs in its own process and keeps running if Buddy closes; Stop ends only that loop's processes.",
            cx,
        ));
        body.into_any_element()
    }

    pub(super) fn browse_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose the repository".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = paths.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let (Some(path), Some(form)) = (paths.into_iter().next(), &this.form) {
                            form.fields["repository"].update(cx, |input, cx| {
                                input.set_value(path.display().to_string(), window, cx)
                            });
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        this.error = Some(
                            "The folder chooser is unavailable. Enter the repository path instead."
                                .into(),
                        )
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn render_detail(&self, id: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(run) = self.run(id) else {
            return muted(
                if self.loaded {
                    "This run no longer exists."
                } else {
                    "Loading run…"
                },
                cx,
            )
            .into_any_element();
        };
        let launch = &run.request.launch;
        let status_color = state_color(run.state, cx);
        let mut actions = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .debug_selector(|| "ralph-detail-actions".into())
            .child(div().text_lg().child(title(run, &self.templates)))
            .child(
                h_flex()
                    .items_center()
                    .gap_1()
                    .text_color(status_color)
                    .child(
                        Icon::new(state_icon(run.state))
                            .size(zpx(14.))
                            .text_color(status_color),
                    )
                    .child(run.state.label()),
            );
        let (stop, retry, edit) = (id.to_owned(), id.to_owned(), launch.clone());
        if run.state.is_active() {
            if self.stop_confirm.as_deref() == Some(id) {
                let confirm = id.to_owned();
                actions = actions
                    .child(
                        Button::new("ralph-stop-confirm")
                            .label("Stop now")
                            .danger()
                            .disabled(self.stopping)
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.stop(confirm.clone(), cx)),
                            ),
                    )
                    .child(
                        Button::new("ralph-stop-keep")
                            .label("Keep running")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.stop_confirm = None;
                                cx.notify();
                            })),
                    );
            } else {
                actions = actions.child(
                    Button::new("ralph-stop")
                        .label(if run.state == RunState::Stopping {
                            "Stopping…"
                        } else {
                            "Stop loop"
                        })
                        .disabled(self.stopping || run.state == RunState::Stopping)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.stop_confirm = Some(stop.clone());
                            cx.notify();
                        })),
                );
            }
        } else {
            actions = actions
                .child(
                    Button::new("ralph-retry")
                        .label("Retry")
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| this.retry(retry.clone(), cx))),
                )
                .child(
                    Button::new("ralph-edit")
                        .label("Edit and launch")
                        .disabled(self.busy || self.catalog.is_none())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.new_form(edit.script.clone(), Some(&edit), window, cx)
                        })),
                );
        }
        let mut body = v_flex().gap_2().child(actions);
        if self.stop_confirm.as_deref() == Some(id) && run.state.is_active() {
            body = body.child(div().whitespace_normal().child(
                "Stop this loop? Its processes end now. Commits and branches it already made stay.",
            ));
        }
        let started = run
            .status
            .as_ref()
            .map_or(run.request.created_at, |status| status.started_at);
        let mut place_parts = vec![];
        if let Some(binding) = &launch.github_binding {
            place_parts.push(format!("Bound: {}", binding.display_slug));
        }
        if !launch.repository.as_os_str().is_empty() {
            place_parts.push(launch.repository.display().to_string());
        }
        if let Some(account) = &launch.account {
            place_parts.push(format!("GitHub: {account}"));
        }
        let place = place_parts.join(" · ");
        let mut progress_card = v_flex()
            .gap_2()
            .p_3()
            .rounded_md()
            .bg(cx.theme().secondary)
            .border_1()
            .border_color(cx.theme().border)
            .debug_selector(|| "ralph-progress-card".into())
            .child(
                div()
                    .text_size(zpx(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Progress"),
            )
            .child(muted(
                format!(
                    "Model: {} · Provider: {} · Agent: {} · Branch: {}",
                    or_default(&launch.model),
                    or_default(&launch.provider),
                    or_default(&launch.dev_agent),
                    branch(run)
                ),
                cx,
            ));
        if let Some((current, total, pct)) = iteration_progress(run) {
            progress_card = progress_card.child(render_progress_bar(
                "ralph-detail-progress".into(),
                Some("Iteration"),
                current,
                total,
                pct,
                cx,
            ));
        }
        if let Some((current, total, pct)) = cycle_progress(run) {
            progress_card = progress_card.child(render_progress_bar(
                "ralph-detail-cycle-progress".into(),
                Some("Cycle"),
                current,
                total,
                pct,
                cx,
            ));
        }
        if let Some(status) = &run.status {
            let tiles = stat_tiles(&status.progress.stats);
            if !tiles.is_empty() {
                progress_card = progress_card.child(render_stats_grid(&tiles, cx));
            }
        }
        let mut footer = format!("Started {} · {}", local_time(started), progress(run));
        if let Some(code) = run.status.as_ref().and_then(|status| status.exit_code) {
            footer.push_str(&format!(" · Exit code {code}"));
        }
        progress_card = progress_card
            .child(muted(footer, cx))
            .children(advanced_summary(launch).map(|text| muted(text, cx)));
        body = body.child(muted(place, cx)).child(progress_card);
        if let Some(error) = run.error() {
            body = body.child(
                div()
                    .whitespace_normal()
                    .text_color(cx.theme().danger)
                    .debug_selector(|| "ralph-run-error".into())
                    .child(error),
            );
        }
        let (lines, cut) = &self.output;
        let shown = &lines[lines.len().saturating_sub(SHOWN_LINES)..];
        let earlier = *cut || shown.len() < lines.len();
        let mut log_content = v_flex().gap_0p5();
        if shown.is_empty() {
            log_content = log_content.child(SharedString::from(if run.state.is_active() {
                "Waiting for output…"
            } else {
                "No output."
            }));
        } else {
            // Coalesce consecutive plain lines into one element while keeping per-line
            // styling for headers, separators, stats, commands and errors.
            let mut plain_batch: Vec<&str> = Vec::new();
            let flush_plain = |target: gpui_kit::Div, batch: &mut Vec<&str>| -> gpui_kit::Div {
                if batch.is_empty() {
                    return target;
                }
                let joined = batch.join("\n");
                batch.clear();
                target.child(div().whitespace_normal().child(SharedString::from(joined)))
            };
            for line in shown {
                let kind = classify_log_line(line);
                if kind == LogLineKind::Plain {
                    plain_batch.push(line.as_str());
                    continue;
                }
                log_content = flush_plain(log_content, &mut plain_batch);
                let styled = match kind {
                    LogLineKind::Header => div()
                        .whitespace_normal()
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(cx.theme().info)
                        .child(SharedString::from(line.clone())),
                    LogLineKind::Separator => div()
                        .whitespace_normal()
                        .text_color(cx.theme().muted_foreground)
                        .child(SharedString::from(line.clone())),
                    LogLineKind::Stats => div()
                        .whitespace_normal()
                        .text_color(cx.theme().success)
                        .child(SharedString::from(line.clone())),
                    LogLineKind::Command => div()
                        .whitespace_normal()
                        .text_color(cx.theme().warning)
                        .child(SharedString::from(line.clone())),
                    LogLineKind::Error => div()
                        .whitespace_normal()
                        .text_color(cx.theme().danger)
                        .child(SharedString::from(line.clone())),
                    LogLineKind::Plain => unreachable!(),
                };
                log_content = log_content.child(styled);
            }
            log_content = flush_plain(log_content, &mut plain_batch);
        }
        body = body
            .child(div().text_lg().pt_2().child("Log"))
            .children(earlier.then(|| muted("Earlier lines are in the log file.", cx)))
            .child(
                div()
                    .id("ralph-log")
                    .debug_selector(|| "ralph-log".into())
                    .track_scroll(&self.log_scroll)
                    .overflow_y_scroll()
                    .max_h(zpx(360.))
                    .p_2()
                    .rounded_md()
                    .bg(cx.theme().muted)
                    .font_family(cx.theme().mono_font_family.clone())
                    .whitespace_normal()
                    .child(log_content),
            )
            .child(muted(
                format!(
                    "Log file: {}",
                    self.runs_root
                        .as_ref()
                        .map(|root| root.join(id).join("output.log").display().to_string())
                        .unwrap_or_default()
                ),
                cx,
            ));
        body.into_any_element()
    }

    pub(super) fn render_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.catalog.is_some()
            && let Some(handoff) = self.pending_handoff.take()
        {
            self.notice = None;
            self.open_handoff(handoff, window, cx);
        }
        let content = match self.page.clone() {
            Page::Dashboard => self.render_dashboard(cx),
            Page::Launch => match &self.form {
                Some(form) => self.render_form(form, cx),
                None => self.render_dashboard(cx),
            },
            Page::Detail(id) => self.render_detail(&id, cx),
        };
        v_flex()
            .id("ralph-view")
            .size_full()
            .overflow_y_scroll()
            .child(self.render_header(cx))
            .child(div().px(zpx(20.)).child(self.render_messages(cx)))
            .child(v_flex().px(zpx(20.)).py(zpx(16.)).child(content))
            .into_any_element()
    }
}

/// The branch the loop printed; until then, what was asked for. ralph.ps1 adds a random
/// suffix to a requested name.
pub(super) fn branch(run: &Run) -> String {
    if let Some(branch) = run
        .status
        .as_ref()
        .and_then(|status| status.progress.branch.clone())
    {
        return branch;
    }
    // Ralph Issues scans the checkout as it is; Ralph PR works on the pull request's branch.
    match run.request.launch.script {
        Script::Issues => return "current checkout".into(),
        Script::Pr => return "the pull request's branch".into(),
        _ => {}
    }
    match run.request.launch.branch.as_str() {
        "" => "created by the loop".into(),
        prefix => format!("{prefix}-… (suffix added by the loop)"),
    }
}

/// The Advanced options a run was launched with, or `None` when it used none.
pub(super) fn advanced_summary(launch: &buddy_core::ralph::launch::Launch) -> Option<String> {
    let mut parts = vec![];
    if !launch.work_until.is_empty() {
        parts.push(format!("work until {}", launch.work_until));
    }
    if launch.skip_review {
        parts.push("skip review".into());
    }
    if launch.no_pr {
        parts.push("no pull request".into());
    }
    if launch.announce {
        parts.push("announce".into());
    }
    (!parts.is_empty()).then(|| format!("Options: {}", parts.join(" · ")))
}

fn or_default(value: &str) -> &str {
    if value.is_empty() { "default" } else { value }
}

#[cfg(test)]
mod log_style_tests {
    use super::*;

    #[test]
    fn log_viewer_keeps_5000_lines_and_classifies_special_lines() {
        assert_eq!(SHOWN_LINES, 5000);
        assert_eq!(classify_log_line("=========="), LogLineKind::Separator);
        assert_eq!(
            classify_log_line("=== Iteration 1 ==="),
            LogLineKind::Header
        );
        assert_eq!(classify_log_line("$ git status"), LogLineKind::Command);
        assert_eq!(classify_log_line("Error: build failed"), LogLineKind::Error);
        assert_eq!(classify_log_line("[Buddy] Stopped."), LogLineKind::Stats);
        assert_eq!(classify_log_line("normal output line"), LogLineKind::Plain);
    }
}
