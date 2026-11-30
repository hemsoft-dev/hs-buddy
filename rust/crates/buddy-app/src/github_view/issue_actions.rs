//! Electron's issue list row menu (IssueContextMenu.tsx): View Details,
//! Start Ralph Loop, Copy Link and Open on GitHub, in that order.
//!
//! Invariant: an entry acts only on the list read its menu opened on. The
//! menu holds that read's ticket; a click acts only while the same read is
//! still the shown one (same account and list, not refreshed, paged or left
//! since) and still holds the issue. Otherwise nothing is sent and the
//! status says to open the menu again. A menu opened while the list is
//! loading has no read to act on, so its entries are disabled.
use super::data::ListedIssue;
use super::*;
use buddy_core::github::{RepositoryRef, RequestTicket};
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};

#[cfg(test)]
mod tests;

/// The entries of Electron's issue menu, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum IssueAction {
    ViewDetails,
    StartRalph,
    CopyLink,
    OpenOnGitHub,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct IssueMenuEntry {
    pub label: &'static str,
    pub enabled: bool,
    pub action: IssueAction,
}

/// What an open issue menu acts on: the list read it opened on and the issue.
#[derive(Debug, Clone)]
pub(super) struct IssueTarget {
    list: RequestTicket,
    repository: RepositoryRef,
    number: u64,
}

pub(super) const ISSUE_MENU_STALE: &str =
    "This issue list changed since its menu opened. Open the menu again.";

/// Electron's list handoff prompt body: the list has no issue body, so the
/// loop is told to read the issue (RepoIssueList.tsx, dispatchRalphLaunch).
fn list_prompt_body(repository: &RepositoryRef, number: u64) -> String {
    format!(
        "Read the full issue details from GitHub ({}#{number}) and implement the fix.",
        repository.full_name()
    )
}

impl GitHubView {
    /// The issue a row's menu applies to. Only the repository issue lists
    /// offer it, as only Electron's issue list does.
    pub(super) fn listed_issue<'a>(&self, row: &'a data::Row) -> Option<&'a ListedIssue> {
        if matches!(
            self.route,
            Route::Repository(_, RepoTab::Issues | RepoTab::ClosedIssues)
        ) {
            row.issue.as_ref()
        } else {
            None
        }
    }

    /// The identity a menu opened now acts on, or none while the list loads.
    pub(super) fn issue_target(&self, issue: &ListedIssue) -> Option<IssueTarget> {
        if self.loading {
            return None;
        }
        Some(IssueTarget {
            list: self.selection.ticket()?,
            repository: issue.repository.clone(),
            number: issue.number,
        })
    }

    /// The issue as the menu's list read shows it, if that read is still
    /// the shown one and still holds it.
    pub(super) fn current_issue(&self, target: &IssueTarget) -> Option<ListedIssue> {
        if self.loading || !self.selection.accepts(&target.list) {
            return None;
        }
        self.data
            .as_ref()?
            .rows
            .iter()
            .filter_map(|row| self.listed_issue(row))
            .find(|issue| issue.repository == target.repository && issue.number == target.number)
            .cloned()
    }

    /// Electron's entries for the issue; all disabled when the menu has no
    /// current list read to act on.
    pub(super) fn issue_menu_entries(&self, issue: Option<&ListedIssue>) -> Vec<IssueMenuEntry> {
        let live = issue.is_some();
        let open = issue.is_some_and(|issue| issue.open);
        vec![
            IssueMenuEntry {
                label: "View Details",
                enabled: live,
                action: IssueAction::ViewDetails,
            },
            IssueMenuEntry {
                // Native opens the Ralph form without starting a loop, so the
                // entry ends in an ellipsis; Electron's closed label is kept.
                label: if open || !live {
                    "Start Ralph Loop…"
                } else {
                    "Issue Closed"
                },
                enabled: open,
                action: IssueAction::StartRalph,
            },
            IssueMenuEntry {
                label: "Copy Link",
                enabled: live,
                action: IssueAction::CopyLink,
            },
            IssueMenuEntry {
                label: "Open on GitHub",
                enabled: live,
                action: IssueAction::OpenOnGitHub,
            },
        ]
    }

    /// Run an entry of an open issue menu, if its list read is still shown.
    pub(super) fn run_issue_action(
        &mut self,
        target: &IssueTarget,
        action: IssueAction,
        cx: &mut Context<Self>,
    ) {
        self.run_issue_action_with(target, action, cx, Self::record_open);
    }

    /// [`Self::run_issue_action`], recording View Details' open with
    /// `record`, as Electron's issue tab counts it.
    pub(super) fn run_issue_action_with(
        &mut self,
        target: &IssueTarget,
        action: IssueAction,
        cx: &mut Context<Self>,
        record: impl FnOnce(GitHubOpen, &App),
    ) {
        let Some(issue) = self.current_issue(target) else {
            self.status = Some(ISSUE_MENU_STALE.into());
            cx.notify();
            return;
        };
        if !self
            .issue_menu_entries(Some(&issue))
            .iter()
            .any(|entry| entry.action == action && entry.enabled)
        {
            return;
        }
        let ListedIssue {
            repository, number, ..
        } = &issue;
        let url = format!("{}/issues/{number}", repository.web_url());
        match action {
            IssueAction::ViewDetails => {
                self.open_with(Route::Issue(repository.clone(), *number), cx, record);
            }
            IssueAction::StartRalph => {
                let handoff = crate::ralph_view::Handoff::issue(
                    *number,
                    &issue.title,
                    &list_prompt_body(repository, *number),
                    self.local_repository(repository.owner(), repository.name(), cx),
                    self.ralph_account(),
                )
                .in_repository(repository.full_name());
                cx.emit(GitHubEvent::StartRalph(handoff));
            }
            IssueAction::CopyLink => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(url));
                self.status = Some(format!(
                    "Link copied · {} #{number}",
                    repository.full_name()
                ));
                cx.notify();
            }
            IssueAction::OpenOnGitHub => cx.open_url(&url),
        }
    }

    /// An issue row with Electron's right-click menu. The menu reads the
    /// view when it opens, so its target is the list read shown then.
    pub(super) fn issue_row_menu(
        &self,
        index: usize,
        item: gpui_kit::Div,
        issue: ListedIssue,
        cx: &mut Context<Self>,
    ) -> gpui_kit::AnyElement {
        let view = cx.entity().downgrade();
        item.id(format!("github-item-row-{index}"))
            .debug_selector(move || format!("github-item-row-{index}"))
            .context_menu(move |mut menu, _, cx| {
                let Some(entity) = view.upgrade() else {
                    return menu;
                };
                let this = entity.read(cx);
                let target = this.issue_target(&issue);
                let shown = target
                    .as_ref()
                    .and_then(|target| this.current_issue(target));
                let target = target.filter(|_| shown.is_some());
                for entry in this.issue_menu_entries(shown.as_ref()) {
                    let (view, target) = (view.clone(), target.clone());
                    menu = menu.item(
                        PopupMenuItem::new(entry.label)
                            .disabled(!entry.enabled)
                            .on_click(move |_, _, cx| {
                                if let Some(target) = &target {
                                    let _ = view.update(cx, |this, cx| {
                                        this.run_issue_action(target, entry.action, cx)
                                    });
                                }
                            }),
                    );
                }
                menu
            })
            .into_any_element()
    }
}
