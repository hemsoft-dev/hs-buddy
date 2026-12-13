//! Electron's issue list row menu (IssueContextMenu.tsx): View Details,
//! Start Ralph Loop, Copy Link and Open on GitHub, in that order.
//!
//! Invariant: an entry acts only on the list read its menu opened on. The
//! menu holds that read's ticket; a click acts only while the same read is
//! still the shown one (same account and list, not refreshed, paged or left
//! since) and still holds the issue. Otherwise nothing is sent and the
//! status says to open the menu again. A menu opened while the list is
//! loading has no read to act on, so its entries are disabled.
//!
//! Start Ralph Loop… first reads the issue as the list's account and opens
//! the form with its title and body, exactly as the issue page's Start Ralph
//! loop… does, so the text a loop will act on is in the prompt the user
//! reviews before Launch. Electron's row tells the agent to fetch the issue
//! itself instead. The read is held to the same invariant: when it finishes
//! after a refresh, a route change or an account switch, or after another
//! row's read replaced it, it is dropped and nothing opens.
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
    issue_id: Option<u64>,
    repository: RepositoryRef,
    number: u64,
}

pub(super) const ISSUE_MENU_STALE: &str =
    "This issue list changed since its menu opened. Open the menu again.";

/// The menu entry while its issue is read for the Ralph form.
pub(super) const READING_ISSUE: &str = "Reading issue…";

/// Start Ralph Loop…'s read of an issue, until it finishes or is replaced.
pub(super) struct IssueRead {
    id: u64,
    target: IssueTarget,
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
            issue_id: issue.id,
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

    /// Whether Start Ralph Loop… is reading `issue` for the shown list.
    pub(super) fn reading_issue(&self, issue: &ListedIssue) -> bool {
        self.issue_read.as_ref().is_some_and(|read| {
            read.target.repository == issue.repository
                && read.target.number == issue.number
                && self.selection.accepts(&read.target.list)
        })
    }

    /// Electron's entries for the issue; all disabled when the menu has no
    /// current list read to act on.
    pub(super) fn issue_menu_entries(&self, issue: Option<&ListedIssue>) -> Vec<IssueMenuEntry> {
        let live = issue.is_some();
        let reading = issue.is_some_and(|issue| self.reading_issue(issue));
        let open = issue.is_some_and(|issue| issue.open) && !reading;
        vec![
            IssueMenuEntry {
                label: "View Details",
                enabled: live,
                action: IssueAction::ViewDetails,
            },
            IssueMenuEntry {
                // Native opens the Ralph form without starting a loop, so the
                // entry ends in an ellipsis; Electron's closed label is kept.
                label: if reading {
                    READING_ISSUE
                } else if open || !live {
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
            IssueAction::StartRalph => self.read_issue_for_ralph(target.clone(), cx),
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

    /// Read the issue as the list's account for the Ralph form; see the
    /// module's invariant.
    fn read_issue_for_ralph(&mut self, target: IssueTarget, cx: &mut Context<Self>) {
        self.issue_reads += 1;
        let id = self.issue_reads;
        let client = self.clients.for_account(target.list.account.clone());
        let (repository, number) = (target.repository.clone(), target.number);
        self.status = Some(format!(
            "Reading {} #{number} for the Ralph form…",
            repository.full_name()
        ));
        self.issue_read = Some(IssueRead { id, target });
        let rx =
            Runtime::global(cx).spawn(async move { client.issue(&repository, number, true).await });
        cx.spawn(async move |this, cx| {
            let result = match rx.await {
                Ok(Ok(detail)) => Ok(detail),
                Ok(Err(error)) => Err(error.to_string()),
                Err(_) => Err("the read stopped".into()),
            };
            this.update(cx, |this, cx| this.finish_issue_read(id, result, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// Open the Ralph form with the issue read `id` returned, as the issue
    /// page does, if that read is still the current one for the shown list.
    pub(super) fn finish_issue_read(
        &mut self,
        id: u64,
        result: Result<github::IssueDetail, String>,
        cx: &mut Context<Self>,
    ) {
        // A later click replaced this read: it is dropped.
        let Some(read) = self.issue_read.take_if(|read| read.id == id) else {
            return;
        };
        let IssueTarget {
            repository, number, ..
        } = &read.target;
        let name = format!("{} #{number}", repository.full_name());
        if self.current_issue(&read.target).is_none() {
            // Refreshed, left or shown for another account meanwhile. Say so
            // only on the list the read came from.
            if self
                .selection
                .ticket()
                .is_some_and(|shown| shown.resource == read.target.list.resource)
            {
                self.status = Some(ISSUE_MENU_STALE.into());
            }
            cx.notify();
            return;
        }
        match result {
            Ok(detail) => {
                // Verify the freshly fetched issue has the exact same globally unique
                // GitHub issue ID as the displayed row, defeating same-slug repo reuse.
                if let Some(expected_issue_id) = read.target.issue_id
                    && detail.issue.id != Some(expected_issue_id)
                {
                    self.status = Some(ISSUE_MENU_STALE.into());
                    cx.notify();
                    return;
                }
                let Some(binding) = detail.repository_id.and_then(|id| {
                    buddy_core::ralph::binding::GitHubBinding::new(
                        id,
                        detail.repository_full_name.clone(),
                    )
                    .ok()
                }) else {
                    self.status = Some(format!(
                        "Could not verify the repository identity for {name}. Nothing was opened."
                    ));
                    cx.notify();
                    return;
                };
                // The issue page's handoff: the title and body the user
                // reviews in the form before Launch.
                let handoff = crate::ralph_view::Handoff::issue(
                    binding,
                    *number,
                    &detail.issue.title,
                    &detail.body,
                    self.local_repository(repository.owner(), repository.name(), cx),
                    self.ralph_account(),
                );
                self.status = None;
                cx.emit(GitHubEvent::StartRalph(handoff));
            }
            Err(why) => {
                self.status = Some(format!(
                    "Could not read {name} for the Ralph form: {why}. Nothing was opened."
                ));
            }
        }
        cx.notify();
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
