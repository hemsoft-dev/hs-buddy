use super::*;
use buddy_core::todoist::{DayKind, Task, WriteKind, project_tasks};
use gpui_kit::component::Sizable as _;
use gpui_kit::{AnyElement, InteractiveElement, StatefulInteractiveElement};

const PAGE: usize = 30;
const PROJECT_PAGE: usize = 8;

impl TodoistView {
    pub(super) fn toggle_calendar_group(
        &mut self,
        account: &Id,
        group: &str,
        cx: &mut Context<Self>,
    ) {
        // A retained callback must not alter another account or project view.
        if self.pane == Pane::Projects
            || self
                .data
                .as_ref()
                .is_none_or(|data| &data.account != account)
        {
            return;
        }
        let key = format!("{}:{group}", account.as_str());
        if !self.collapsed_days.remove(&key) {
            self.collapsed_days.insert(key);
        }
        self.task_page = 0;
        self.delete_target = None;
        cx.notify();
    }

    /// Hide the task while Todoist completes it, as Electron does.
    pub(super) fn complete_task(&mut self, id: Id, cx: &mut Context<Self>) {
        if !self.can_task(&id, WriteKind::Complete) {
            return;
        }
        self.operate(Operation::Submit(TaskChange::Complete(id.clone())), cx);
        if self.busy {
            self.completing = Some(id);
            cx.notify();
        }
    }

    pub(super) fn can_write(&self) -> bool {
        !self.busy && self.data.is_some() && self.planner.as_ref().is_some_and(Planner::can_submit)
    }

    pub(super) fn can_create(&self) -> bool {
        self.can_write()
            && self
                .planner
                .as_ref()
                .is_some_and(|planner| planner.can_create_in(self.project.as_ref()))
    }

    pub(super) fn can_task(&self, id: &Id, action: WriteKind) -> bool {
        self.can_write()
            && self
                .planner
                .as_ref()
                .is_some_and(|planner| planner.can_change_task(id, action))
    }

    pub(super) fn select_pane(&mut self, pane: Pane, cx: &mut Context<Self>) {
        if self.busy || self.editor.is_some() {
            return;
        }
        crate::view_activity::record(cx);
        if pane != Pane::Projects
            && self
                .data
                .as_ref()
                .is_some_and(|data| matches!(data.coverage, Coverage::Project(_)))
        {
            self.operate(Operation::Load(Coverage::Calendar, pane, None), cx);
        } else {
            self.pane = pane;
            if pane == Pane::Projects
                && self
                    .data
                    .as_ref()
                    .is_none_or(|data| data.coverage == Coverage::Calendar)
            {
                self.project = None;
            }
            self.task_page = 0;
            self.delete_target = None;
            cx.notify();
        }
    }

    fn select_project(&mut self, project: Id, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        crate::view_activity::record(cx);
        if self.data.as_ref().is_some_and(|data| {
            data.coverage == Coverage::All || data.coverage == Coverage::Project(project.clone())
        }) {
            self.project = Some(project);
            self.task_page = 0;
            self.delete_target = None;
            cx.notify();
        } else {
            self.operate(
                Operation::Load(
                    Coverage::Project(project.clone()),
                    Pane::Projects,
                    Some(project),
                ),
                cx,
            );
        }
    }

    pub(super) fn render_task_controls(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut body = v_flex().gap_3();
        if self.catalog.is_some() {
            let coverage = self.data.as_ref().map(|data| &data.coverage);
            body = body.child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(div().whitespace_normal().child(match coverage {
                        Some(Coverage::All) => "Loaded scope: all active tasks.",
                        Some(Coverage::Calendar) => "Loaded scope: overdue tasks and the next seven days. Open a project to include its undated tasks.",
                        Some(Coverage::Project(_)) => "Loaded scope: the selected project, including undated tasks.",
                        None => "Choose calendar tasks or a project to load a smaller scope. No partial task list was loaded.",
                    }))
                    .child(
                        Button::new("todoist-load-calendar")
                            .small()
                            .label("Load calendar tasks")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.operate(Operation::Load(Coverage::Calendar, Pane::Upcoming, None), cx)
                            })),
                    )
                    .child(
                        Button::new("todoist-load-all")
                            .small()
                            .label("Load all tasks")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.operate(Operation::Load(Coverage::All, Pane::Today, None), cx)
                            })),
                    ),
            );
        }
        let available_projects = self
            .catalog
            .as_ref()
            .map(|catalog| catalog.projects.as_slice())
            .or_else(|| self.data.as_ref().map(|data| data.projects.as_slice()))
            .unwrap_or(&[]);
        if self.pane == Pane::Projects {
            let projects: Vec<_> = available_projects
                .iter()
                .filter(|project| !project.archived && !project.deleted)
                .collect();
            let mut choices = h_flex().flex_wrap().gap_2();
            for project in projects
                .iter()
                .skip(self.project_page * PROJECT_PAGE)
                .take(PROJECT_PAGE)
            {
                let id = project.id.clone();
                choices = choices.child(
                    Button::new(format!("todoist-project-{}", id.as_str()))
                        .label(project.name.clone())
                        .selected(self.project.as_ref() == Some(&id))
                        .disabled(self.busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.select_project(id.clone(), cx);
                        })),
                );
            }
            body = body.child(choices).child(
                h_flex()
                    .debug_selector(|| "todoist-project-pagination".into())
                    .gap_2()
                    .child(
                        Button::new("todoist-project-prev")
                            .label("Previous projects")
                            .disabled(self.project_page == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.project_page = this.project_page.saturating_sub(1);
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("todoist-project-next")
                            .label("Next projects")
                            .disabled((self.project_page + 1) * PROJECT_PAGE >= projects.len())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.project_page += 1;
                                cx.notify();
                            })),
                    ),
            );
        }
        body.into_any_element()
    }

    pub(super) fn render_tasks(&self, count: &mut usize, cx: &mut Context<Self>) -> AnyElement {
        let mut body = v_flex().gap_2().flex_1().min_h_0();
        if self.pane == Pane::Projects && self.project.is_none() {
            let projects = self
                .catalog
                .as_ref()
                .map(|catalog| catalog.projects.as_slice())
                .or_else(|| self.data.as_ref().map(|data| data.projects.as_slice()))
                .unwrap_or(&[]);
            return body
                .child(
                    div().child(
                        if !projects
                            .iter()
                            .any(|project| !project.archived && !project.deleted)
                        {
                            "No active projects."
                        } else {
                            "Choose a project to see its tasks, including tasks without a due date."
                        },
                    ),
                )
                .into_any_element();
        }
        let Some(data) = &self.data else {
            return body
                .child(div().child(if self.busy {
                    "Loading tasks…"
                } else {
                    "Connect or choose a scope to load your tasks."
                }))
                .into_any_element();
        };
        let project_by_id: std::collections::HashMap<_, _> = data
            .projects
            .iter()
            .map(|project| (&project.id, project))
            .collect();
        if self.pane == Pane::Projects
            && let Some(project) = self.project.as_ref().and_then(|id| project_by_id.get(id))
            && let Some(notice) = project.access_notice()
        {
            body = body.child(div().whitespace_normal().child(notice));
        }
        struct SectionGroup {
            collapse_key: String,
            heading: String,
            date: Option<jiff::civil::Date>,
            tasks: Vec<Task>,
        }

        let needle = self.filter.read(cx).value().to_lowercase();
        let matches_filter = |task: &Task| -> bool {
            // Electron hides a task as soon as Complete is clicked.
            self.completing.as_ref() != Some(&task.id)
                && (task.content.to_lowercase().contains(&needle)
                    || task.description.to_lowercase().contains(&needle)
                    || task
                        .labels
                        .iter()
                        .any(|label| label.to_lowercase().contains(&needle))
                    || project_by_id
                        .get(&task.project_id)
                        .is_some_and(|project| project.name.to_lowercase().contains(&needle)))
        };

        let mut sections: Vec<SectionGroup> = Vec::new();
        if self.pane == Pane::Projects {
            if let Some(project) = &self.project {
                let tasks: Vec<Task> = project_tasks(&data.tasks, project)
                    .into_iter()
                    .filter(&matches_filter)
                    .collect();
                if !tasks.is_empty() {
                    sections.push(SectionGroup {
                        collapse_key: "Project tasks".to_owned(),
                        heading: "Project tasks".to_owned(),
                        date: None,
                        tasks,
                    });
                }
            }
        } else {
            let today = match data.calendar.today_at(data.now()) {
                Ok(day) => day,
                Err(error) => {
                    return body
                        .child(div().child(error.to_string()))
                        .into_any_element();
                }
            };
            let tomorrow = today.tomorrow().ok();
            match data.calendar.schedule(
                &data.tasks,
                data.now(),
                if self.pane == Pane::Today { 1 } else { 7 },
            ) {
                Ok(groups) => {
                    for group in groups {
                        let (collapse_key, heading, date) = match group.kind {
                            DayKind::Overdue => ("Overdue".to_owned(), "Overdue".to_owned(), None),
                            DayKind::Date(day) => {
                                let formatted = day.strftime("%a, %b %-d, %Y").to_string();
                                let heading = if day == today {
                                    format!("Today · {formatted}")
                                } else if tomorrow == Some(day) {
                                    format!("Tomorrow · {formatted}")
                                } else {
                                    formatted.clone()
                                };
                                (formatted, heading, Some(day))
                            }
                        };
                        let tasks: Vec<Task> =
                            group.tasks.into_iter().filter(&matches_filter).collect();
                        let keep_empty =
                            self.pane == Pane::Upcoming && needle.is_empty() && date.is_some();
                        if !tasks.is_empty() || keep_empty {
                            sections.push(SectionGroup {
                                collapse_key,
                                heading,
                                date,
                                tasks,
                            });
                        }
                    }
                }
                Err(error) => {
                    return body
                        .child(div().child(error.to_string()))
                        .into_any_element();
                }
            }
        }

        let matching_count: usize = sections.iter().map(|section| section.tasks.len()).sum();
        let matching_tasks = matching_count > 0;
        *count = matching_count;
        if self.pane != Pane::Projects {
            let mut controls = h_flex().flex_wrap().gap_1();
            for (index, section) in sections.iter().enumerate() {
                let account = data.account.clone();
                let group = section.collapse_key.clone();
                let collapsed = self
                    .collapsed_days
                    .contains(&format!("{}:{group}", account.as_str()));
                let label = format!(
                    "{} {} ({})",
                    if collapsed { "Expand" } else { "Collapse" },
                    section.heading,
                    section.tasks.len()
                );
                controls = controls.child(
                    Button::new(("todoist-calendar-day", index))
                        .small()
                        .label(label.clone())
                        .accessibility_label(label)
                        .selected(!collapsed)
                        .tab_stop(true)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_calendar_group(&account, &group, cx);
                        })),
                );
            }
            body = body.child(controls);
            sections.retain(|section| {
                !self.collapsed_days.contains(&format!(
                    "{}:{}",
                    data.account.as_str(),
                    section.collapse_key
                ))
            });
        }

        let total_rows: usize = sections.iter().map(|section| section.tasks.len()).sum();
        let page = self.task_page.min(total_rows.saturating_sub(1) / PAGE);
        let page_start = page * PAGE;
        let page_end = page_start + PAGE;
        let mut list = v_flex()
            .gap_2()
            // Each task scope starts at its own first row. A stable shared ID
            // carries Upcoming's offset into an already selected project.
            .id(format!(
                "todoist-task-list-{}-{}-{page}",
                match self.pane {
                    Pane::Today => "today",
                    Pane::Upcoming => "upcoming",
                    Pane::Projects => "projects",
                },
                self.project.as_ref().map(Id::as_str).unwrap_or("")
            ))
            .debug_selector(|| "todoist-task-list-viewport".into())
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .w_full();

        let mut seen_tasks = 0usize;
        let mut rendered_row_index = 0usize;
        let mut rendered_any_section = false;
        for section in &sections {
            let section_start = seen_tasks;
            let section_end = section_start + section.tasks.len();
            seen_tasks = section_end;

            let show_empty_section = section.tasks.is_empty()
                && ((section_start >= page_start && section_start < page_end)
                    || (total_rows <= page_end && section_start == total_rows));
            let slice_start = page_start.saturating_sub(section_start);
            let slice_end = page_end
                .saturating_sub(section_start)
                .min(section.tasks.len());
            let has_visible_tasks = slice_start < slice_end;

            if !has_visible_tasks && !show_empty_section {
                continue;
            }
            rendered_any_section = true;

            let mut header_row = h_flex().items_center().justify_between().gap_2().child(
                div()
                    .text_lg()
                    .child(format!("{} ({})", section.heading, section.tasks.len())),
            );
            if let Some(day) = section.date {
                let day_str = day.to_string();
                header_row = header_row.child(
                    Button::new(format!("todoist-day-add-{day_str}"))
                        .small()
                        .label("+")
                        .accessibility_label(format!("Add task for {day_str}"))
                        .disabled(!self.can_create() || self.editor.is_some())
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.open_inline_add(day, window, cx);
                        })),
                );
            }
            list = list.child(header_row);

            if let Some((active_day, input)) = &self.inline_add
                && section.date == Some(*active_day)
            {
                let submit_day = *active_day;
                list = list.child(
                    h_flex()
                        .gap_2()
                        .items_center()
                        .pb_2()
                        .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, cx| {
                            if event.keystroke.key == "escape" {
                                this.cancel_inline_add(cx);
                            }
                        }))
                        .child(div().flex_1().child(Input::new(input)))
                        .child(
                            Button::new("todoist-inline-add-submit")
                                .label("Add")
                                .disabled(!self.can_create())
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.submit_inline_add(submit_day, cx);
                                })),
                        )
                        .child(
                            Button::new("todoist-inline-add-cancel")
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.cancel_inline_add(cx);
                                })),
                        ),
                );
            }

            if section.tasks.is_empty() {
                list = list.child(
                    div()
                        .text_color(cx.theme().muted_foreground)
                        .pb_2()
                        .child("No tasks"),
                );
                continue;
            }

            for task in &section.tasks[slice_start..slice_end] {
                let index = rendered_row_index;
                rendered_row_index += 1;
                let project = project_by_id
                    .get(&task.project_id)
                    .map(|project| project.name.as_str())
                    .unwrap_or("Unknown project");
                let due = task
                    .due
                    .as_ref()
                    .map(|due| {
                        format!(
                            "{}{}",
                            due.source_datetime.as_deref().unwrap_or(&due.source_date),
                            if due.recurring { " · recurring" } else { "" }
                        )
                    })
                    .unwrap_or_else(|| "No due date".into());
                let edit = task.clone();
                let complete = task.id.clone();
                let delete = task.id.clone();
                let mut row = v_flex()
                    .debug_selector(move || format!("todoist-task-row-{index}"))
                    .gap_1()
                    .pb_2()
                    .border_b_1()
                    .border_color(cx.theme().border)
                    .child(div().whitespace_normal().child(task.content.clone()))
                    .child(
                        div()
                            .whitespace_normal()
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("{} · {project} · {due}", task.priority.label())),
                    );
                if !task.labels.is_empty() {
                    row = row.child(
                        div()
                            .whitespace_normal()
                            .child(format!("Labels: {}", task.labels.join(", "))),
                    );
                }
                row = row.child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            Button::new(format!("todoist-complete-{}", task.id.as_str()))
                                .small()
                                .label("Complete")
                                .disabled(!self.can_task(&task.id, WriteKind::Complete))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.complete_task(complete.clone(), cx)
                                })),
                        )
                        .child(
                            Button::new(format!("todoist-edit-{}", task.id.as_str()))
                                .small()
                                .label("Edit")
                                .disabled(!self.can_task(&task.id, WriteKind::Edit))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_editor(Some(edit.clone()), window, cx)
                                })),
                        )
                        .child(
                            Button::new(format!("todoist-delete-{}", task.id.as_str()))
                                .small()
                                .label("Delete")
                                .disabled(!self.can_task(&task.id, WriteKind::Delete))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.delete_target = Some(delete.clone());
                                    cx.notify();
                                })),
                        ),
                );
                if self.delete_target.as_ref() == Some(&task.id) {
                    let target = task.id.clone();
                    row = row
                        .child(
                            div()
                                .whitespace_normal()
                                .child("Delete this task from Todoist? This cannot be undone."),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    Button::new("todoist-confirm-delete")
                                        .label("Confirm deletion")
                                        .disabled(!self.can_task(&task.id, WriteKind::Delete))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.delete_target = None;
                                            this.operate(
                                                Operation::Submit(TaskChange::Delete(
                                                    target.clone(),
                                                )),
                                                cx,
                                            );
                                        })),
                                )
                                .child(
                                    Button::new("todoist-cancel-delete")
                                        .label("Keep task")
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.delete_target = None;
                                            cx.notify();
                                        })),
                                ),
                        );
                }
                list = list.child(row);
            }
        }
        if total_rows == 0 && !rendered_any_section {
            list = list.child(div().child(if matching_tasks {
                "All matching tasks are in collapsed days."
            } else if needle.is_empty() {
                "No tasks in this view."
            } else {
                "No tasks match this filter."
            }));
        }
        body.child(list)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("todoist-task-prev")
                            .label("Previous tasks")
                            .disabled(page == 0)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.task_page = this.task_page.saturating_sub(1);
                                this.delete_target = None;
                                cx.notify();
                            })),
                    )
                    .child(div().child(format!("{total_rows} tasks · page {}", page + 1)))
                    .child(
                        Button::new("todoist-task-next")
                            .label("Next tasks")
                            .disabled((page + 1) * PAGE >= total_rows)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.task_page += 1;
                                this.delete_target = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}
