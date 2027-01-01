//! Native assistant tools retain their own requests and selection state.
pub(crate) mod chat;
#[cfg(test)]
mod contrast_tests;
mod enterprise;
pub(crate) mod markdown;
pub(crate) mod model_picker;
mod palette;
mod premium_badge;
mod recent;
mod results;
mod sessions;
#[cfg(test)]
mod sidebar_tests;
mod usage;

use gpui_kit::assets::IconName;
use gpui_kit::base::Selectable;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement, Render,
    StatefulInteractiveElement as _, Styled, TestSupportExt as _, Window, div,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pane {
    Chat,
    Review,
    Results,
    Sessions,
    Usage,
}

pub struct CopilotView {
    pane: Pane,
    chat: Entity<chat::ChatView>,
    review: Entity<chat::ChatView>,
    review_opened: bool,
    results: Entity<results::ResultsView>,
    sessions: Entity<sessions::SessionsView>,
    usage: Entity<usage::UsageView>,
    /// Electron's sidebar "Recent Results" section starts collapsed.
    recent_expanded: bool,
    /// Prompt-derived labels remembered for tracked saved-result tabs so opening
    /// a result tab keeps its readable label instead of falling back to a raw ID.
    tracked_result_labels: std::collections::HashMap<String, String>,
}
pub(crate) enum CopilotEvent {
    /// A saved prompt run received its result ID; open a tracked result tab in
    /// the global tab bar without interrupting the user's current chat view.
    TrackResultTab { id: String, label: String },
}
impl gpui_kit::EventEmitter<CopilotEvent> for CopilotView {}

impl CopilotView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let chat = cx.new(|cx| chat::ChatView::new(window, cx));
        cx.subscribe(&chat, |this, _, event: &chat::ChatEvent, cx| match event {
            chat::ChatEvent::OpenResult(id) => this.open_result(id.clone(), cx),
            chat::ChatEvent::TrackResultTab { id, label } => {
                this.tracked_result_labels.insert(id.clone(), label.clone());
                cx.emit(CopilotEvent::TrackResultTab {
                    id: id.clone(),
                    label: label.clone(),
                });
            }
            chat::ChatEvent::RecentChanged => cx.notify(),
        })
        .detach();
        let review = cx.new(|cx| chat::ChatView::new(window, cx));
        cx.subscribe(
            &review,
            |this, _, event: &chat::ChatEvent, cx| match event {
                chat::ChatEvent::OpenResult(id) => this.open_result(id.clone(), cx),
                chat::ChatEvent::TrackResultTab { id, label } => {
                    this.tracked_result_labels.insert(id.clone(), label.clone());
                    cx.emit(CopilotEvent::TrackResultTab {
                        id: id.clone(),
                        label: label.clone(),
                    });
                }
                chat::ChatEvent::RecentChanged => {
                    this.chat.update(cx, |chat, cx| chat.refresh_recent(cx));
                    cx.notify();
                }
            },
        )
        .detach();
        let results = cx.new(|cx| results::ResultsView::new(window, cx));
        cx.subscribe(&results, |this, _, event: &results::ResultsEvent, cx| {
            this.chat.update(cx, |chat, cx| {
                // A result known to be gone leaves Recent at once, even if
                // the read that follows fails.
                if let results::ResultsEvent::Removed(id) = event {
                    this.tracked_result_labels.remove(id);
                    chat.forget_recent(id, cx);
                }
                chat.refresh_recent(cx)
            })
        })
        .detach();
        let sessions = cx.new(|cx| sessions::SessionsView::new(window, cx));
        cx.observe(&results, |_, _, cx| cx.notify()).detach();
        cx.observe(&sessions, |_, _, cx| cx.notify()).detach();
        Self {
            pane: Pane::Chat,
            chat,
            review,
            review_opened: false,
            results,
            sessions,
            usage: cx.new(|cx| usage::UsageView::new(window, cx)),
            recent_expanded: false,
            tracked_result_labels: std::collections::HashMap::new(),
        }
    }

    /// A Recent row, in the prompt box or the sidebar: the result's tab.
    fn open_result(&mut self, id: String, cx: &mut Context<Self>) {
        crate::view_activity::record(cx);
        self.select(Pane::Results, cx);
        self.results
            .update(cx, |results, cx| results.inspect(id, cx));
    }
    pub fn set_default_account(&mut self, account: Option<String>, cx: &mut Context<Self>) {
        self.chat
            .update(cx, |chat, cx| chat.set_default_account(account.clone(), cx));
        self.review
            .update(cx, |review, cx| review.set_default_account(account, cx));
    }
    pub fn prepare_review(
        &mut self,
        client: buddy_core::github::GitHubClient,
        pull: buddy_core::github::PullRef,
        cx: &mut Context<Self>,
    ) {
        self.prepare_review_with(client, pull, None, cx);
    }
    /// The PR's review preparation opens in a dedicated Review PR pane so an
    /// active Chat conversation is never disrupted or refused.
    pub fn prepare_review_with(
        &mut self,
        client: buddy_core::github::GitHubClient,
        pull: buddy_core::github::PullRef,
        re_review: Option<chat::review_since::ReReview>,
        cx: &mut Context<Self>,
    ) {
        self.review_opened = true;
        self.select(Pane::Review, cx);
        self.review.update(cx, |review, cx| {
            review.prepare_review_with(client, pull, re_review, cx)
        });
    }
    /// A PR page's AI review run: its saved result, and with `publish` (the
    /// run's PR) its publication confirmation, prepared once the result has
    /// loaded and only if the result is for that PR.
    pub fn open_saved_result(
        &mut self,
        id: String,
        publish: Option<buddy_core::github::PullRef>,
        cx: &mut Context<Self>,
    ) {
        self.select(Pane::Results, cx);
        self.results
            .update(cx, |results, cx| results.inspect_with(id, publish, cx));
    }
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.set_active(active && self.pane == Pane::Chat, cx);
            // The sidebar lists Recent beside every pane; Chat reads it itself.
            if active && self.pane != Pane::Chat {
                chat.refresh_recent(cx);
            }
        });
        self.review.update(cx, |review, cx| {
            review.set_active(active && self.pane == Pane::Review, cx);
        });
        if active && self.pane == Pane::Results {
            self.results.update(cx, |results, cx| results.activate(cx));
        }
        if active && self.pane == Pane::Usage {
            self.usage.update(cx, |usage, cx| usage.activate(cx));
        }
        if active && self.pane == Pane::Sessions {
            self.sessions
                .update(cx, |sessions, cx| sessions.activate(cx));
        }
    }
    #[cfg(test)]
    pub(crate) fn showing_usage(&self) -> bool {
        self.pane == Pane::Usage
    }

    /// `copilot-usage`: the dashboard's Open Usage action.
    pub(crate) fn show_usage(&mut self, cx: &mut Context<Self>) {
        self.select(Pane::Usage, cx);
    }

    fn select(&mut self, pane: Pane, cx: &mut Context<Self>) {
        self.pane = pane;
        self.set_active(true, cx);
        cx.notify();
    }
}
impl Render for CopilotView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let body = div().flex_1().min_h_0().w_full();
        let body = match self.pane {
            Pane::Chat => body.child(self.chat.clone()),
            Pane::Review => body.child(self.review.clone()),
            Pane::Results => body.child(self.results.clone()),
            Pane::Sessions => body.child(self.sessions.clone()),
            Pane::Usage => body.child(self.usage.clone()),
        };
        v_flex().size_full().p_4().child(body)
    }
}

impl CopilotView {
    fn toggle_recent(&mut self, cx: &mut Context<Self>) {
        self.recent_expanded = !self.recent_expanded;
        // Electron's list is live; native reads it again when it is opened.
        if self.recent_expanded {
            self.chat.update(cx, |chat, cx| chat.refresh_recent(cx));
        }
        cx.notify();
    }

    /// Electron's sidebar "Recent Results" section: the 15 newest results,
    /// each with its status icon, label and age. A row opens its result.
    pub(crate) fn sidebar(&mut self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        let quiet = palette::quiet_text(cx.theme());
        let expanded = self.recent_expanded;
        use crate::shell::sidebar;
        let mut entries = vec![("New Prompt", Pane::Chat, IconName::Sparkles)];
        if self.review_opened || self.pane == Pane::Review {
            entries.push(("Review PR", Pane::Review, IconName::GitPullRequest));
        }
        entries.extend([
            ("All Results", Pane::Results, IconName::FileText),
            ("Copilot Usage", Pane::Usage, IconName::Zap),
            ("Session Explorer", Pane::Sessions, IconName::Database),
        ]);
        let mut list = v_flex()
            .id("copilot-sidebar")
            .size_full()
            .px_2()
            .py_1()
            .overflow_y_scroll()
            .child(sidebar::group(IconName::Send, "Prompt", cx))
            .children(
                entries
                    .into_iter()
                    .enumerate()
                    .map(|(index, (label, pane, icon))| {
                        sidebar::row(
                            ("copilot-pane", index),
                            icon,
                            label,
                            self.pane == pane,
                            false,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::view_activity::record(cx);
                            this.select(pane, cx);
                        }))
                    }),
            )
            .child(
                Button::new("copilot-sidebar-recent")
                    .ghost()
                    .compact()
                    .w_full()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_1()
                            .child(Icon::new(if expanded {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            }))
                            .child("Recent Results"),
                    )
                    // A Kit button has no expanded state, so its name says it.
                    .accessibility_label(if expanded {
                        "Recent Results, expanded"
                    } else {
                        "Recent Results, collapsed"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_recent(cx))),
            );
        if !expanded {
            return sidebar::panel("Copilot", cx).child(list).into_any_element();
        }
        let shown = (self.pane == Pane::Results)
            .then(|| self.results.read(cx).selected_id().map(str::to_owned))
            .flatten();
        let recent = self.chat.read(cx).recent();
        if recent.rows.is_empty() {
            list = list.child(sidebar_note(
                "copilot-sidebar-empty",
                "No results yet",
                quiet,
            ));
        }
        // Only a failed rows read; an unknown active count is simply not shown.
        if recent.unavailable {
            list = list.child(sidebar_note(
                "copilot-sidebar-not-refreshed",
                "Recent results could not be refreshed.",
                quiet,
            ));
        }
        let now = recent::now_ms();
        let mut rows = Vec::new();
        for (index, row) in recent.rows.iter().enumerate() {
            let id = row.id.clone();
            let label = recent::sidebar_label(row);
            let age = recent::age(row, now);
            let color = recent::status_color(row.status, cx.theme());
            rows.push(
                Button::new(("copilot-sidebar-result", index))
                    .ghost()
                    .w_full()
                    .selected(shown.as_deref() == Some(row.id.as_str()))
                    .accessibility_label(recent::accessible_name(row, now))
                    .tooltip(row.prompt_preview.clone())
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .gap_2()
                            .items_center()
                            .children(
                                recent::status_icon(row.status)
                                    .map(|icon| Icon::new(icon).xsmall().text_color(color)),
                            )
                            .child(div().flex_1().min_w_0().truncate().child(label))
                            .child(div().flex_none().text_color(quiet).child(age)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.open_result(id.clone(), cx))),
            );
        }
        list = list.children(rows);
        if recent.sidebar_partial {
            list = list.child(sidebar_note(
                "copilot-sidebar-partial",
                "Some recent results were too large to list here. Saved results has them all.",
                quiet,
            ));
        }
        sidebar::panel("Copilot", cx).child(list).into_any_element()
    }

    /// Build a global tab destination for a tracked saved Copilot result.
    pub(crate) fn result_destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        id: String,
        label: String,
    ) -> crate::shell::navigation::Destination {
        let mut destination =
            crate::shell::navigation::Destination::section(Some(crate::app::Section::Copilot));
        destination.key = format!("copilot:result:{id}");
        destination.label = label;
        destination.restore = std::rc::Rc::new(move |_, cx| {
            entity.update(cx, |view, cx| view.open_result(id.clone(), cx));
        });
        destination
    }

    pub(crate) fn destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        cx: &gpui_kit::App,
    ) -> crate::shell::navigation::Destination {
        let pane = self.pane;
        let child = match pane {
            Pane::Results => Some(self.results.read(cx).destination(self.results.clone())),
            Pane::Sessions => Some(self.sessions.read(cx).destination(self.sessions.clone())),
            _ => None,
        };
        let mut destination =
            crate::shell::navigation::Destination::section(Some(crate::app::Section::Copilot));
        destination.key = child
            .as_ref()
            .map(|d| d.key.clone())
            .unwrap_or_else(|| format!("copilot:{}", pane as usize));
        destination.label = child.as_ref().map(|d| d.label.clone()).unwrap_or_else(|| {
            match pane {
                Pane::Chat => "Copilot: Prompt",
                _ => "Copilot Usage",
            }
            .into()
        });
        if let Some(id) = destination.key.strip_prefix("copilot:result:")
            && destination.label == format!("Result: {id}")
            && let Some(tracked) = self.tracked_result_labels.get(id)
        {
            destination.label = tracked.clone();
        }
        destination.restore = std::rc::Rc::new(move |window, cx| {
            entity.update(cx, |view, cx| view.select(pane, cx));
            if let Some(child) = &child {
                (child.restore)(window, cx);
            }
        });
        destination
    }
}

/// A note under the section, as text a screen reader also reads: plain
/// GPUI text has no accessibility node.
fn sidebar_note(id: &'static str, text: &'static str, color: gpui_kit::Hsla) -> impl IntoElement {
    div()
        .id(id)
        .role(gpui_kit::Role::Status)
        .aria_label(text)
        .test_support()
        .px_2()
        .text_color(color)
        .child(text)
}

#[cfg(test)]
mod tracked_result_tab_tests {
    use super::*;

    #[gpui_kit::test]
    fn opening_tracked_result_tab_keeps_prompt_label_instead_of_raw_id(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let config = buddy_core::config::AppConfig::default();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(crate::settings::Settings::new(config.clone()));
        });
        let (view, visual) = cx.add_window_view(CopilotView::new);
        visual.update(|window, cx| {
            let mut tabs = crate::shell::navigation::Tabs::default();
            let dest = view.update(cx, |this, _| {
                this.tracked_result_labels
                    .insert("res-opaque-123".into(), "Result: Summarize diffs".into());
                this.result_destination(
                    view.clone(),
                    "res-opaque-123".into(),
                    "Result: Summarize diffs".into(),
                )
            });
            tabs.open_background(dest.clone());
            // Opening the tracked result tab triggers restore -> open_result -> destination().
            (dest.restore)(window, cx);
            let reopened = view.read(cx).destination(view.clone(), cx);
            assert_eq!(reopened.key, "copilot:result:res-opaque-123");
            assert_eq!(reopened.label, "Result: Summarize diffs");
            tabs.open(reopened);
            assert_eq!(tabs.items[0].label, "Result: Summarize diffs");
        });
    }
}
