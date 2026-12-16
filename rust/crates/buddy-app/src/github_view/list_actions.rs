//! Actions on a PR list row, as Electron's PR card offers them: its Approve
//! button (PRItem.tsx) and its right-click menu (PRContextMenu.tsx). Writes
//! go through the PR page's confirmation and `GitHubClient::execute`.
use super::data::ListedPull;
use super::*;
use buddy_core::github::{ConfirmedWrite, PullRef, RequestTicket, WriteReceipt};
use std::sync::atomic::Ordering;

#[cfg(test)]
mod address_tests;
#[cfg(test)]
mod injection_property_tests;
#[cfg(test)]
mod tests;

/// Where a confirmation prepared from a PR list row came from. The write is
/// scoped to its PR and source account, and is refused once the list it was
/// prepared from has been reloaded, left, or its source account removed.
pub(super) struct ListOrigin {
    list: RequestTicket,
    scope: SelectionState,
    account: AccountScope,
}

impl ListOrigin {
    pub(super) fn confirm(
        self,
        current: &SelectionState,
        pending: PendingWrite,
        account_available: bool,
    ) -> Result<ConfirmedWrite, GitHubError> {
        if !account_available || !current.accepts(&self.list) {
            return Err(GitHubError::StaleConfirmation);
        }
        pending.confirm(&self.scope)
    }

    pub(super) fn account(&self) -> &AccountScope {
        &self.account
    }
}

/// A list row's write, kept per account and PR while the view lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum RowWrite {
    Running(&'static str),
    Done(&'static str),
    Failed(String),
}

impl RowWrite {
    pub(super) fn text(&self) -> &str {
        match self {
            Self::Running(text) | Self::Done(text) => text,
            Self::Failed(text) => text.as_str(),
        }
    }
}

/// A payload handed to the assistant, waiting for what it did with it.
pub(super) struct Handoff {
    subject: String,
    name: String,
    label: String,
}

/// The entries of Electron's PR card menu, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RowAction {
    AiReview,
    RequestCopilot,
    AddressComments,
    Approve,
    CopyLink,
    Bookmark,
}

/// Shown on a row whose PR is write-locked: the PR page's rule, so only a
/// reload of the PR's Reviews tab, the approval's and Copilot request's
/// recovery route, re-enables its writes. Reloading the list does not.
pub(super) const ROW_LOCKED: &str =
    "Reload the item before trying again: refresh this pull request's Reviews tab.";

/// What an open row menu acts on: the PR and the account its list showed.
/// Each entry looks the PR up again in the list shown when it is clicked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RowTarget {
    account: AccountScope,
    pull: PullRef,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MenuEntry {
    pub label: String,
    pub enabled: bool,
    pub action: RowAction,
}

impl GitHubView {
    /// The PR a row's actions apply to. Only the PR lists offer them, as only
    /// Electron's PR list cards do.
    pub(super) fn listed<'a>(&self, row: &'a data::Row) -> Option<&'a ListedPull> {
        if matches!(self.route, Route::Pulls(_)) {
            row.listed.as_ref()
        } else {
            None
        }
    }

    pub(super) fn row_write(&self, pull: &ListedPull) -> Option<&RowWrite> {
        self.row_writes
            .get(&write_lock_key(&pull.account, &pull.target))
    }

    /// While a write runs, a read loads or a confirmation is open, a row
    /// starts no other write, as the PR page's controls do.
    fn rows_busy(&self) -> bool {
        self.write_busy || self.loading || self.pending.is_some()
    }

    /// Whether the row may start a GitHub write to its PR: open, source
    /// account still configured, nothing else running, and not locked by an
    /// earlier write from the row or the PR page.
    fn row_writable(&self, pull: &ListedPull) -> bool {
        pull.open
            && !self.rows_busy()
            && self.pull_account_available(&pull.account)
            && !self.write_locked_for(&pull.account, &pull.target)
    }

    /// Why the row's writes are disabled after an earlier write.
    pub(super) fn row_locked(&self, pull: &ListedPull) -> Option<&'static str> {
        self.write_locked_for(&pull.account, &pull.target)
            .then_some(ROW_LOCKED)
    }

    /// The identity an open row menu acts on: always the row's own source
    /// account, never the view's org-browsing account selector.
    pub(super) fn row_target(&self, pull: &ListedPull) -> Option<RowTarget> {
        Some(RowTarget {
            account: pull.account.clone(),
            pull: pull.target.clone(),
        })
    }

    /// The row as the list shows it now, if the list is still a PR list, the
    /// row's source account is still configured, and the same account/PR pair
    /// is still listed.
    pub(super) fn current_listed(&self, target: &RowTarget) -> Option<ListedPull> {
        if !matches!(self.route, Route::Pulls(_)) || !self.pull_account_available(&target.account) {
            return None;
        }
        self.data
            .as_ref()?
            .rows
            .iter()
            .filter_map(|row| self.listed(row))
            .find(|listed| listed.target == target.pull && listed.account == target.account)
            .cloned()
    }

    /// Electron's card button: "Approved" once you approved, otherwise
    /// "Approve". Native confirms first, as the PR page does, and, like the
    /// PR page, does not offer to approve a closed or merged PR.
    pub(super) fn approve_control(&self, pull: &ListedPull) -> (&'static str, bool) {
        if pull.i_approved {
            ("Approved", false)
        } else {
            ("Approve…", self.row_writable(pull))
        }
    }

    /// The row's Approve button: Electron's cards have one, its list view
    /// only the menu.
    pub(super) fn row_approve(&self, pull: &ListedPull) -> Option<(&'static str, bool)> {
        (self.view_mode == ViewMode::Card).then(|| self.approve_control(pull))
    }

    fn bookmarked(&self, repo: &github::RepositoryRef) -> bool {
        self.bookmarks.as_ref().is_some_and(|items| {
            items
                .iter()
                .any(|item| item.target().ok().as_ref() == Some(repo))
        })
    }

    pub(super) fn menu_entries(&self, pull: &ListedPull) -> Vec<MenuEntry> {
        let writable = self.row_writable(pull);
        let repo = &pull.target.repository;
        let (approve, approve_enabled) = if pull.i_approved {
            ("Already Approved", false)
        } else {
            ("Approve…", writable)
        };
        let bookmark = if self.bookmarked(repo) {
            format!("Unbookmark {}", repo.name())
        } else {
            format!("Bookmark {}", repo.name())
        };
        let account_ready = self.pull_account_available(&pull.account);
        vec![
            MenuEntry {
                label: "Request AI Review…".into(),
                enabled: account_ready,
                action: RowAction::AiReview,
            },
            MenuEntry {
                label: "Request Copilot Review…".into(),
                enabled: writable,
                action: RowAction::RequestCopilot,
            },
            // Electron labels it with the unresolved count its list read and
            // disables it at none. Native's list reads only the PR's thread
            // count, so it is disabled when the PR has no threads at all and
            // counts the unresolved ones when clicked.
            MenuEntry {
                label: if pull.threads == 0 {
                    "No Unresolved Comments".into()
                } else {
                    "Address Unresolved Comments".into()
                },
                enabled: account_ready && pull.threads > 0 && self.addressing.is_none(),
                action: RowAction::AddressComments,
            },
            MenuEntry {
                label: approve.into(),
                enabled: approve_enabled,
                action: RowAction::Approve,
            },
            MenuEntry {
                label: "Copy Link".into(),
                enabled: true,
                action: RowAction::CopyLink,
            },
            MenuEntry {
                label: bookmark,
                // As the repository page's control: bookmarks must be loaded.
                enabled: !self.write_busy && self.bookmarks.is_some(),
                action: RowAction::Bookmark,
            },
        ]
    }

    /// Run a menu entry on the PR as the list shows it now. The menu was
    /// built from the row when it opened; if the list was reloaded, left or
    /// shown for another account since, the entry is checked against the
    /// current row, or refused when the PR is no longer listed.
    pub(super) fn run_row_action(
        &mut self,
        target: &RowTarget,
        action: RowAction,
        cx: &mut Context<Self>,
    ) {
        let Some(pull) = self.current_listed(target) else {
            self.status = Some("This pull request is no longer in the shown list.".into());
            cx.notify();
            return;
        };
        let pull = &pull;
        if !self
            .menu_entries(pull)
            .iter()
            .any(|entry| entry.action == action && entry.enabled)
        {
            return;
        }
        match action {
            RowAction::AiReview => {
                cx.emit(GitHubEvent::PrepareAssistantReview(
                    self.clients.for_account(pull.account.clone()),
                    pull.target.clone(),
                ));
            }
            RowAction::AddressComments => self.address_comments(target, pull, cx),
            RowAction::RequestCopilot => self.prepare_listed(
                pull.account.clone(),
                WriteAction::RequestCopilot {
                    pull: pull.target.clone(),
                },
                cx,
            ),
            RowAction::Approve => self.prepare_listed(
                pull.account.clone(),
                WriteAction::Approve {
                    pull: pull.target.clone(),
                    head_sha: pull.head_sha.clone(),
                },
                cx,
            ),
            RowAction::CopyLink => {
                cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(pull.target.web_url()));
                self.status = Some(format!(
                    "Link copied · {} #{}",
                    pull.target.repository.full_name(),
                    pull.target.number
                ));
                cx.notify();
            }
            RowAction::Bookmark => self.bookmark_exact(
                pull.target.repository.clone(),
                pull.repo_full_name.clone(),
                Some(pull.account.organization().to_string()),
                cx,
            ),
        }
    }

    /// Electron's Address Unresolved Comments: read the PR's unresolved
    /// review threads as the list's account and send the assistant
    /// Electron's prompt with them. The payload is frozen here (J1, see
    /// `copilot_view::chat::inject`): the account, the PR and the head the
    /// list shows, the prompt and both models are taken at the click.
    ///
    /// J4: the click's generation is invalidated by any route change, list
    /// read (Refresh included), account change and by leaving the view. The
    /// read checks it before each request and stops when it is stale; one
    /// completing under an older generation does nothing. J5: nothing is
    /// sent when no unresolved thread fits the context budget. The read also
    /// checks that the PR's head is still the one the list showed.
    fn address_comments(&mut self, target: &RowTarget, pull: &ListedPull, cx: &mut Context<Self>) {
        let client = self.clients.for_account(target.account.clone());
        let head = pull.head_sha.clone();
        let pull = pull.target.clone();
        // Electron reads `copilot.premiumModel` when the entry is clicked.
        let copilot = &Settings::global(cx).config.copilot;
        let (model, fallback) = (copilot.premium_model.clone(), copilot.model.clone());
        let account = target.account.username().to_string();
        let name = format!("{} #{}", pull.repository.full_name(), pull.number);
        let subject = format!("{name} at {}", head.get(..7).unwrap_or(head.as_str()));
        self.address_generation.fetch_add(1, Ordering::SeqCst);
        let click = address_comments::Click::new(&self.address_generation);
        self.addressing = Some(target.clone());
        self.status = Some(format!("Reading the unresolved review threads of {name}…"));
        let rx = Runtime::global(cx).spawn(address_comments::read(
            client,
            pull.clone(),
            head,
            click.clone(),
        ));
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if !click.current() {
                    return;
                }
                this.addressing = None;
                this.status = Some(match result {
                    Ok(Ok(address_comments::Found::Threads(unresolved))) => {
                        let label = unresolved.label();
                        // Settled by what the assistant does with it.
                        this.handoff = Some(Handoff {
                            subject: subject.clone(),
                            name: name.clone(),
                            label: label.clone(),
                        });
                        cx.emit(GitHubEvent::SendAssistantPrompt(
                            crate::copilot_view::chat::AssistantPrompt {
                                origin: Some(click.clone()),
                                prompt: address_comments::prompt(&pull),
                                model: Some(model),
                                fallback_model: Some(fallback),
                                account: Some(account),
                                subject: Some(subject),
                                context: Some(unresolved.context),
                                context_label: Some(label.clone()),
                            },
                        ));
                        format!("Handing to Copilot Assistant · {name} · {label}…")
                    }
                    Ok(Ok(address_comments::Found::Nothing)) => {
                        format!("{name} has no unresolved review comments.")
                    }
                    Ok(Ok(address_comments::Found::TooLarge { count })) => format!(
                        "Nothing was sent: none of {name}'s {count} unresolved review threads fits the assistant's context budget. Open them on GitHub."
                    ),
                    Ok(Ok(address_comments::Found::HeadMoved { head })) => format!(
                        "Nothing was sent: {name} changed since the list was read (its head is now {}). Refresh the list and choose Address Unresolved Comments again.",
                        head.get(..7).unwrap_or(head.as_str())
                    ),
                    // Unreachable while the click is current; nothing to say.
                    Ok(Ok(address_comments::Found::Stale)) => return,
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => "Reading the review threads stopped. Try again.".into(),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// What the assistant did with the payload this list handed it: the
    /// status says whether it started, waits in the queue or was refused.
    /// A reply for an earlier hand-off is ignored.
    pub(crate) fn assistant_took(
        &mut self,
        subject: Option<&str>,
        outcome: Option<crate::copilot_view::chat::InjectOutcome>,
        cx: &mut Context<Self>,
    ) {
        use crate::copilot_view::chat::InjectOutcome;
        let Some(handoff) = self
            .handoff
            .take_if(|handoff| subject == Some(handoff.subject.as_str()))
        else {
            return;
        };
        let Handoff { name, label, .. } = handoff;
        self.status = Some(match outcome {
            Some(InjectOutcome::Started) => format!("Sent to Copilot Assistant · {name} · {label}"),
            Some(InjectOutcome::Queued) => {
                format!("Queued in Copilot Assistant · {name} · {label}")
            }
            Some(InjectOutcome::Refused) => format!(
                "Not sent: Copilot Assistant already holds a queued prompt. Send or discard it, then choose Address Unresolved Comments for {name} again."
            ),
            Some(InjectOutcome::Dropped) => format!(
                "Not sent: the pull request list changed before the prompt for {name} could be sent."
            ),
            None => {
                format!("Not sent: the assistant closed before the prompt for {name} reached it.")
            }
        });
        cx.notify();
    }

    /// J4: a route, list or account change, or leaving the view, ends the
    /// current click's read; its completion will do nothing.
    pub(super) fn invalidate_addressing(&mut self) {
        self.address_generation.fetch_add(1, Ordering::SeqCst);
        if self.addressing.take().is_some() {
            self.status = Some(
                "Address Unresolved Comments stopped: the pull request list changed before its review threads were read. Choose it again."
                    .into(),
            );
        }
    }

    /// Open the PR page's confirmation for a write from a list row, bound to
    /// the row's exact source account rather than the org-browsing selector.
    pub(super) fn prepare_listed(
        &mut self,
        account: AccountScope,
        action: WriteAction,
        cx: &mut Context<Self>,
    ) {
        if self.rows_busy()
            || !matches!(self.route, Route::Pulls(_))
            || !self.pull_account_available(&account)
            || self.write_locked_for(&account, action.pull())
        {
            return;
        }
        let Some(list) = self.selection.ticket() else {
            return;
        };
        let mut scope = SelectionState::default();
        scope.select(Some(account.clone()), action.pull().key());
        scope.begin();
        self.pending_nudge = None;
        match PendingWrite::new(&scope, action) {
            Ok(pending) => {
                self.pending = Some(pending);
                self.pending_list = Some(ListOrigin {
                    list,
                    scope,
                    account,
                });
            }
            Err(error) => self.status = Some(error.to_string()),
        }
        cx.notify();
    }

    /// A confirmed list write has started.
    pub(super) fn start_row_write(&mut self, key: &str, action: &WriteAction) {
        let text = match action {
            WriteAction::Approve { .. } => "Approving…",
            _ => "Requesting Copilot review…",
        };
        self.row_writes.insert(key.into(), RowWrite::Running(text));
    }

    /// Show a list write's outcome on its row. An approval marks only rows
    /// owned by the approving account so another account's row for the same PR
    /// is never marked approved.
    pub(super) fn finish_row_write(
        &mut self,
        key: &str,
        account: &AccountScope,
        approval: bool,
        result: &Result<WriteReceipt, GitHubError>,
    ) {
        match result {
            Ok(receipt) => {
                self.row_writes
                    .insert(key.into(), RowWrite::Done(receipt.label));
                if approval && let Some(data) = &mut self.data {
                    for row in &mut data.rows {
                        if let Some(listed) = &mut row.listed
                            && listed.target == receipt.pull
                            && listed.account == *account
                        {
                            listed.i_approved = true;
                        }
                    }
                }
            }
            Err(error) => {
                self.row_writes
                    .insert(key.into(), RowWrite::Failed(error.to_string()));
            }
        }
    }
}
