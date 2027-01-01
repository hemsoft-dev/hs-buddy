use std::future::Future;

use buddy_core::copilot_backend::{CopilotBackend, Error, HistoryFilter};
use buddy_core::copilot_results::summaries::ResultSummary;
use buddy_core::copilot_results::{ContentState, SavedResult, Status};
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::{
    AnyElement, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement, IntoElement,
    ParentElement, Render, StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div,
};

use super::markdown;
use crate::runtime::Runtime;
use crate::zoom::zpx;
#[path = "results_publish.rs"]
mod publish;
#[path = "results_rerun.rs"]
mod rerun;
#[cfg(test)]
#[path = "results_tests.rs"]
mod tests;

/// Maximum batch size validated by `copilot_backend::history` (25 rows per fetch).
const RESULTS_BATCH_SIZE: u8 = 25;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LoadMode {
    /// Reset the list to the newest batch (initial load, filter change, Refresh).
    Reset,
    /// Append the next older batch from `self.next` (`Load more`).
    Append,
    /// Background 3-second poll while a run is active: refresh the newest batch
    /// without discarding appended older batches, cursor, or current selection.
    LiveRefresh,
}

#[derive(Clone, Copy)]
enum Loading {
    List(uuid::Uuid),
    Detail(uuid::Uuid),
    Delete,
}

/// The saved results changed, so the Recent lists read again.
pub(super) enum ResultsEvent {
    /// A re-run created or finished a result.
    Changed,
    /// This result is gone: deleted here, or found missing when its record
    /// was read again (for example after a lost delete acknowledgment).
    Removed(String),
}
impl gpui_kit::EventEmitter<ResultsEvent> for ResultsView {}

pub(super) struct ResultsView {
    backend: Option<CopilotBackend>,
    category: Entity<InputState>,
    filter: HistoryFilter,
    shown_filter: HistoryFilter,
    pending_open: Option<String>,
    /// A PR page's "Publish to PR…" still owed its confirmation; see
    /// [`PublishIntent`] for the invariant it keeps.
    publish_on_open: Option<PublishIntent>,
    /// Tests: detail reads are recorded here instead of sent, and each
    /// response is delivered with `detail_read`.
    #[cfg(test)]
    offline_reads: Option<Vec<(uuid::Uuid, String)>>,
    rows: Vec<ResultSummary>,
    next: Option<String>,
    done: bool,
    loaded_more: bool,
    live_window: Option<usize>,
    initialized: bool,
    list_loading: bool,
    detail_loading: bool,
    write_loading: bool,
    list_ticket: uuid::Uuid,
    detail_ticket: uuid::Uuid,
    selected_id: Option<String>,
    selected: Option<SavedResult>,
    show_prompt: bool,
    show_error: bool,
    delete_confirm: bool,
    list_error: Option<String>,
    detail_error: Option<String>,
    notice: Option<String>,
    skipped: usize,
    publication: publish::State,
    rerun: rerun::State,
    /// Explicit opt-in for read-only repo-scoped tools when re-running a saved PR review.
    allow_review_tools: bool,
}
/// A PR page's "Publish to PR…": the result to open, the PR its review run
/// was listed under, and the open request that owes the confirmation.
///
/// Invariant P1: the intent belongs to one open request, not to a result id.
/// It is recorded unbound with the click; the next open of its result binds
/// it to that open's detail ticket (a newer open of the same result rebinds
/// it, since a superseded read's response is never delivered). Only the
/// response carrying that ticket consumes it: an earlier in-flight read of
/// the same result, or a read of any other result, never does, so the open
/// it queued is never left without its confirmation. A newer hand-off from
/// a PR page replaces it, and an open of another result that starts (the
/// user chose that result) supersedes the read that owed it and drops it.
struct PublishIntent {
    id: String,
    pull: buddy_core::github::PullRef,
    request: Option<uuid::Uuid>,
}

fn status_label(status: Status) -> &'static str {
    match status {
        Status::Pending => "Pending",
        Status::Running => "Running",
        Status::Completed => "Completed",
        Status::Failed => "Failed",
        Status::Unknown => "Unknown",
    }
}

/// Fetches one history batch starting at `RESULTS_BATCH_SIZE` and halving the
/// requested size when Convex marks a page `SplitRequired` due to large
/// documents, down to 1 row before returning `Error::InvalidResponse`.
async fn fetch_history_batch<F, Fut>(
    mut fetch: F,
) -> Result<buddy_core::copilot_results::summaries::Page<ResultSummary>, Error>
where
    F: FnMut(u8) -> Fut,
    Fut:
        Future<Output = Result<buddy_core::copilot_results::summaries::Page<ResultSummary>, Error>>,
{
    let mut size = RESULTS_BATCH_SIZE;
    loop {
        let page = fetch(size).await?;
        if page.can_append() {
            return Ok(page);
        }
        if size <= 1 {
            return Err(Error::InvalidResponse);
        }
        size = (size / 2).max(1);
    }
}

impl ResultsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let category = cx.new(|cx| InputState::new(window, cx).placeholder("Category"));
        cx.subscribe(&category, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        cx.observe_global::<crate::settings::Settings>(|this, cx| {
            this.publication.pending = None;
            cx.notify();
        })
        .detach();
        Self {
            backend: CopilotBackend::new(&buddy_core::convex_data::convex_url()).ok(),
            category,
            filter: HistoryFilter::All,
            shown_filter: HistoryFilter::All,
            pending_open: None,
            publish_on_open: None,
            #[cfg(test)]
            offline_reads: None,
            rows: Vec::new(),
            next: None,
            done: true,
            loaded_more: false,
            live_window: None,
            initialized: false,
            list_loading: false,
            detail_loading: false,
            write_loading: false,
            list_ticket: uuid::Uuid::new_v4(),
            detail_ticket: uuid::Uuid::new_v4(),
            selected_id: None,
            selected: None,
            show_prompt: false,
            show_error: false,
            delete_confirm: false,
            list_error: None,
            detail_error: None,
            notice: None,
            skipped: 0,
            publication: publish::State::new(crate::data_cache::github_clients(cx)),
            rerun: rerun::State::default(),
            allow_review_tools: false,
        }
    }
    fn busy(&self) -> bool {
        self.list_loading || self.detail_loading || self.write_loading
    }
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        self.publication.pending = None;
        if !self.initialized {
            self.load(true, cx);
        }
        self.schedule_live_refresh(cx);
    }

    fn has_active_results(&self) -> bool {
        let window = self
            .live_window
            .unwrap_or(RESULTS_BATCH_SIZE as usize)
            .min(RESULTS_BATCH_SIZE as usize);
        self.selected
            .as_ref()
            .is_some_and(|r| matches!(r.status, Status::Pending | Status::Running))
            || self
                .rows
                .iter()
                .take(window)
                .any(|row| matches!(row.status, Status::Pending | Status::Running))
    }

    fn schedule_live_refresh(&self, cx: &mut Context<Self>) {
        if !cx.has_global::<Runtime>() || !self.has_active_results() {
            return;
        }
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(3))
                .await;
            let _ = this.update(cx, |this, cx| {
                if !this.busy() && this.has_active_results() {
                    if let Some(id) = this.selected_id.clone()
                        && this
                            .selected
                            .as_ref()
                            .is_some_and(|r| matches!(r.status, Status::Pending | Status::Running))
                    {
                        this.open(id, cx);
                    } else {
                        this.load_mode(LoadMode::LiveRefresh, cx);
                    }
                }
            });
        })
        .detach();
    }
    /// The result shown in the detail, if any.
    pub(super) fn selected_id(&self) -> Option<&str> {
        self.selected_id.as_deref()
    }
    #[cfg(test)]
    pub(super) fn pending_open(&self) -> Option<&str> {
        self.pending_open.as_deref()
    }
    #[cfg(test)]
    pub(super) fn detail_ticket(&self) -> uuid::Uuid {
        self.detail_ticket
    }
    #[cfg(test)]
    pub(super) fn detail_error(&self) -> Option<&str> {
        self.detail_error.as_deref()
    }
    pub(super) fn inspect(&mut self, id: String, cx: &mut Context<Self>) {
        self.inspect_with(id, None, cx);
    }
    /// Open `id`; with `publish`, the PR of the review run it was chosen
    /// from, prepare its publication confirmation once it has loaded, through
    /// the same checks as "Publish to PR…", if the result is for that PR.
    pub(super) fn inspect_with(
        &mut self,
        id: String,
        publish: Option<buddy_core::github::PullRef>,
        cx: &mut Context<Self>,
    ) {
        self.publish_on_open = publish.map(|pull| PublishIntent {
            id: id.clone(),
            pull,
            request: None,
        });
        self.pending_open = Some(id);
        if !self.initialized {
            self.load(true, cx);
        }
        self.flush_open(cx);
    }
    /// Whether detail reads can be started: a Runtime, or a test's record.
    fn can_read(&self, cx: &Context<Self>) -> bool {
        #[cfg(test)]
        if self.offline_reads.is_some() {
            return true;
        }
        cx.has_global::<Runtime>()
    }
    fn flush_open(&mut self, cx: &mut Context<Self>) {
        if !self.busy()
            && self.can_read(cx)
            && let Some(id) = self.pending_open.take()
        {
            self.open(id, cx);
        }
    }
    fn run<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        loading: Loading,
        future: impl Future<Output = T> + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let rx = Runtime::global(cx).spawn(future);
        self.receive(cx, loading, rx, done);
    }
    fn receive<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        loading: Loading,
        rx: futures::channel::oneshot::Receiver<T>,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| match result {
                Ok(value) => done(this, value, cx),
                Err(_) => this.stopped(loading, cx),
            })
            .ok();
        })
        .detach();
    }
    fn stopped(&mut self, loading: Loading, cx: &mut Context<Self>) {
        match loading {
            Loading::List(ticket) if ticket == self.list_ticket => {
                self.list_loading = false;
                self.initialized = true;
                self.filter = self.shown_filter.clone();
                self.list_error = Some("The history request stopped. Try refreshing.".into());
            }
            Loading::Detail(ticket) if ticket == self.detail_ticket => {
                self.detail_loading = false;
                self.detail_error =
                    Some("The detail request stopped. Try opening this record again.".into());
            }
            Loading::Delete => {
                self.write_loading = false;
                self.delete_confirm = false;
                self.detail_error = Some(
                    "Deletion is unconfirmed. Refresh this record before trying again.".into(),
                );
            }
            _ => return,
        }
        self.flush_open(cx);
        self.schedule_live_refresh(cx);
        cx.notify();
    }
    fn load(&mut self, newest: bool, cx: &mut Context<Self>) {
        self.load_mode(
            if newest {
                LoadMode::Reset
            } else {
                LoadMode::Append
            },
            cx,
        );
    }
    fn load_mode(&mut self, mode: LoadMode, cx: &mut Context<Self>) {
        if mode != LoadMode::LiveRefresh {
            self.publication.pending = None;
        }
        if self.busy() || !cx.has_global::<Runtime>() {
            return;
        }
        let Some(backend) = self.backend.clone() else {
            self.list_error = Some("The configured assistant service address is invalid.".into());
            return;
        };
        let cursor = match mode {
            LoadMode::Reset | LoadMode::LiveRefresh => None,
            LoadMode::Append => self.next.clone(),
        };
        let effective_mode = if mode == LoadMode::Append && cursor.is_none() {
            LoadMode::Reset
        } else {
            mode
        };
        let filter = self.filter.clone();
        let shown_filter = filter.clone();
        self.list_loading = true;
        self.list_error = None;
        self.list_ticket = uuid::Uuid::new_v4();
        let ticket = self.list_ticket;
        self.run(
            cx,
            Loading::List(ticket),
            async move {
                fetch_history_batch(|size| {
                    let backend = backend.clone();
                    let cursor = cursor.clone();
                    let filter = filter.clone();
                    async move { backend.history(cursor.as_deref(), size, &filter).await }
                })
                .await
            },
            move |this, result, cx| {
                if this.list_ticket != ticket {
                    return;
                }
                this.list_loading = false;
                this.initialized = true;
                match result {
                    Ok(page) => {
                        this.apply_history_page(shown_filter, page, effective_mode);
                        this.schedule_live_refresh(cx);
                    }
                    Err(error) => {
                        this.filter = this.shown_filter.clone();
                        this.list_error = Some(error.to_string());
                    }
                }
                this.flush_open(cx);
                cx.notify();
            },
        );
        cx.notify();
    }
    fn apply_history_page(
        &mut self,
        shown_filter: HistoryFilter,
        page: buddy_core::copilot_results::summaries::Page<ResultSummary>,
        mode: LoadMode,
    ) {
        self.shown_filter = shown_filter;
        match mode {
            LoadMode::Append => {
                let mut seen: std::collections::HashSet<String> =
                    self.rows.iter().map(|r| r.id.clone()).collect();
                for row in page.rows {
                    if seen.insert(row.id.clone()) {
                        self.rows.push(row);
                    }
                }
                self.skipped = self.skipped.saturating_add(page.skipped);
                self.next = Some(page.continue_cursor);
                self.done = page.is_done;
                self.loaded_more = true;
            }
            LoadMode::LiveRefresh => {
                let fresh_len = page.rows.len();
                self.live_window = Some(fresh_len);
                if page.is_done || !self.loaded_more {
                    self.rows = page.rows;
                    self.skipped = page.skipped;
                    self.next = Some(page.continue_cursor);
                    self.done = page.is_done;
                    self.loaded_more = false;
                } else {
                    let fresh_ids: std::collections::HashSet<String> =
                        page.rows.iter().map(|r| r.id.clone()).collect();
                    let cutoff = page.rows.last().map(|r| r.created_at);
                    let mut merged = page.rows;
                    for row in std::mem::take(&mut self.rows) {
                        if fresh_ids.contains(&row.id) {
                            continue;
                        }
                        // Drop rows strictly newer than the refreshed batch's tail:
                        // they were covered by the newest window and either deleted
                        // or no longer match the active filter.
                        if cutoff.is_some_and(|min_fresh_at| row.created_at > min_fresh_at) {
                            continue;
                        }
                        merged.push(row);
                    }
                    self.rows = merged;
                    // Keep existing older cursor and `done` flag so `Load more` continues smoothly.
                }
            }
            LoadMode::Reset => {
                self.live_window = Some(page.rows.len());
                self.rows = page.rows;
                self.skipped = page.skipped;
                self.next = Some(page.continue_cursor);
                self.done = page.is_done;
                self.loaded_more = false;
                self.selected = None;
                self.selected_id = None;
                self.detail_error = None;
                self.delete_confirm = false;
            }
        }
    }
    fn filter(&mut self, filter: HistoryFilter, cx: &mut Context<Self>) {
        if self.busy() {
            return;
        }
        self.filter = filter;
        self.load(true, cx);
    }
    fn open(&mut self, id: String, cx: &mut Context<Self>) {
        self.publication.pending = None;
        if self.busy() || !self.can_read(cx) {
            return;
        }
        #[cfg(test)]
        let offline = self.offline_reads.is_some();
        #[cfg(not(test))]
        let offline = false;
        let backend = self.backend.clone();
        if backend.is_none() && !offline {
            return;
        }
        if self.selected_id.as_deref() != Some(&id) {
            self.selected = None;
            self.allow_review_tools = false;
        }
        self.selected_id = Some(id.clone());
        self.show_prompt = false;
        self.show_error = false;
        self.delete_confirm = false;
        self.rerun.error = None;
        self.detail_loading = true;
        self.detail_error = None;
        self.notice = None;
        self.detail_ticket = uuid::Uuid::new_v4();
        let ticket = self.detail_ticket;
        // P1: this open owes its result's publish intent; an open of another
        // result supersedes the read that owed one, so that intent is dropped.
        match &mut self.publish_on_open {
            Some(intent) if intent.id == id => intent.request = Some(ticket),
            Some(_) => self.publish_on_open = None,
            None => {}
        }
        #[cfg(test)]
        if let Some(reads) = &mut self.offline_reads {
            reads.push((ticket, id));
            cx.notify();
            return;
        }
        let Some(backend) = backend else {
            return;
        };
        self.run(
            cx,
            Loading::Detail(ticket),
            async move { (id.clone(), backend.detail(&id).await) },
            move |this, (id, result), cx| this.detail_read(ticket, id, result, cx),
        );
        cx.notify();
    }
    pub(super) fn detail_read(
        &mut self,
        ticket: uuid::Uuid,
        id: String,
        result: Result<Option<SavedResult>, Error>,
        cx: &mut Context<Self>,
    ) {
        if self.detail_ticket != ticket {
            return;
        }
        self.detail_loading = false;
        // P1: only the response of the open the intent is bound to consumes it.
        let publish = match &self.publish_on_open {
            Some(intent) if intent.request == Some(ticket) && intent.id == id => {
                self.publish_on_open.take().map(|intent| intent.pull)
            }
            _ => None,
        };
        match result {
            Ok(Some(result)) => {
                self.selected = Some(result);
                if let Some(expected) = publish {
                    self.prepare_publication_for(&expected, cx);
                }
            }
            Ok(None) => {
                // Deleted elsewhere, or by a delete whose acknowledgment was
                // lost: no list keeps offering it.
                self.selected = None;
                self.rows.retain(|row| row.id != id);
                self.detail_error = Some("This saved result no longer exists.".into());
                cx.emit(ResultsEvent::Removed(id));
            }
            Err(error) => self.detail_error = Some(error.to_string()),
        }
        self.flush_open(cx);
        self.schedule_live_refresh(cx);
        cx.notify();
    }
    fn remove(&mut self, cx: &mut Context<Self>) {
        self.publication.pending = None;
        if self.busy() || !self.delete_confirm {
            return;
        }
        let (Some(backend), Some(id)) = (self.backend.clone(), self.selected_id.clone()) else {
            return;
        };
        self.write_loading = true;
        self.detail_error = None;
        self.delete_confirm = false;
        self.run(
            cx,
            Loading::Delete,
            async move { (id.clone(), backend.remove(&id).await) },
            |this, (id, result), cx| this.removed(id, result, cx),
        );
        cx.notify();
    }
    pub(super) fn removed(
        &mut self,
        id: String,
        result: Result<(), Error>,
        cx: &mut Context<Self>,
    ) {
        self.write_loading = false;
        match result {
            Ok(()) => {
                self.rows.retain(|row| row.id != id);
                self.selected = None;
                self.selected_id = None;
                self.notice = Some("Saved result deleted.".into());
                cx.emit(ResultsEvent::Removed(id));
            }
            // The refresh this asks for reads `None` once the record is gone.
            Err(_) => {
                self.detail_error =
                    Some("Deletion is unconfirmed. Refresh this record before trying again.".into())
            }
        }
        self.flush_open(cx);
        self.schedule_live_refresh(cx);
        cx.notify();
    }
    fn detail(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let mut detail = v_flex()
            .id("copilot-saved-detail")
            .flex_1()
            .min_w_0()
            .min_h_0()
            .gap_3()
            .overflow_y_scroll();
        if self.detail_loading {
            detail = detail.child(div().text_color(muted).child("Loading saved result…"));
        }
        if let Some(error) = &self.detail_error {
            detail = detail.child(div().text_color(danger).child(error.clone()));
        }
        if let Some(id) = &self.selected_id {
            let id = id.clone();
            detail = detail.child(
                Button::new("copilot-refresh-result")
                    .label("Refresh this result")
                    .disabled(self.busy())
                    .on_click(cx.listener(move |this, _, _, cx| this.open(id.clone(), cx))),
            );
        }
        let Some(result) = &self.selected else {
            // A re-run keeps its progress and recovery controls in view after
            // the list reloads without its source result.
            return detail
                .children(self.rerun_status(cx))
                .child(
                    div()
                        .text_color(muted)
                        .child("Choose a saved result to read its prompt and answer."),
                )
                .into_any_element();
        };
        let title = if result.category.as_deref()
            == Some(buddy_core::copilot_results::REVIEW_CATEGORY)
            && let Some(pr_title) = result
                .metadata
                .as_ref()
                .and_then(|meta| meta.get("prTitle"))
                .and_then(serde_json::Value::as_str)
                .filter(|t| !t.trim().is_empty())
        {
            format!("PR Review: {pr_title}")
        } else {
            result.prompt_preview()
        };
        let created = jiff::Timestamp::from_millisecond(result.created_at as i64)
            .map(|ts| {
                ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                    .strftime("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|_| "Unknown".into());
        let duration_text = result
            .duration
            .filter(|ms| ms.is_finite() && *ms >= 0.0)
            .map(|ms| format!(" · {}", buddy_core::format::duration(ms)))
            .unwrap_or_default();
        let category_text = result
            .category
            .as_deref()
            .filter(|c| !c.is_empty())
            .map(|c| format!(" · {c}"))
            .unwrap_or_default();
        detail = detail
            .child(div().text_lg().child(title))
            .child(div().text_color(muted).child(format!(
                "{} · {}{category_text}{duration_text} · Created {created}",
                status_label(result.status),
                result.model.as_deref().unwrap_or("Unknown model")
            )));
        if let Some(metadata) = &result.metadata
            && let (Some(owner), Some(repo), Some(number), Some(head)) = (
                metadata["owner"].as_str(),
                metadata["repo"].as_str(),
                result.review_pull_request_number(),
                metadata["reviewedHeadSha"].as_str(),
            )
        {
            detail=detail.child(div().text_color(muted).child(format!("Captured review: {owner}/{repo} #{number} · head {head} · account {}. Freshness has not been checked against GitHub.",metadata["ghAccount"].as_str().unwrap_or("Unknown"))));
        }
        let mut actions = h_flex().flex_wrap().gap_2();
        if let Some(url) = result.pull_request_url() {
            // Electron's result header leads with this action for a pr-review result.
            actions = actions.child(
                Button::new("copilot-saved-open-pr")
                    .label("Open PR on GitHub")
                    .icon(IconName::ExternalLink)
                    .tooltip("Open PR on GitHub")
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        actions = actions
            .child(
                Button::new("copilot-copy-saved-prompt")
                    .label("Copy prompt")
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(result) = &this.selected {
                            cx.write_to_clipboard(ClipboardItem::new_string(result.prompt.clone()));
                            this.notice = Some("Prompt copied.".into());
                            cx.notify();
                        }
                    })),
            )
            .child(
                Button::new("copilot-toggle-saved-prompt")
                    .label(if self.show_prompt {
                        "Hide prompt"
                    } else {
                        "Show prompt"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_prompt = !this.show_prompt;
                        cx.notify();
                    })),
            )
            .children(result.can_rerun().then(|| {
                Button::new("copilot-rerun-saved-prompt")
                    .label("Re-run this prompt")
                    .icon(IconName::RefreshCw)
                    .disabled(self.busy() || self.rerun_busy())
                    .on_click(cx.listener(|this, _, _, cx| this.rerun(cx)))
            }))
            .child(
                Button::new("copilot-delete-saved-result")
                    .label("Delete saved result…")
                    .outline()
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.publication.pending = None;
                        this.delete_confirm = true;
                        cx.notify();
                    })),
            );
        if result.result.is_some() {
            actions = actions.child(
                Button::new("copilot-copy-saved-answer")
                    .label("Copy answer")
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(answer) = this
                            .selected
                            .as_ref()
                            .and_then(|result| result.result.clone())
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(answer));
                            this.notice = Some("Answer copied.".into());
                            cx.notify();
                        }
                    })),
            );
        }
        detail = detail.child(actions);
        if result.is_pr_review() {
            let repo_scope = self.review_rerun_repo_path(result, cx);
            let repo_label = result.review_repo_name().unwrap_or("repository");
            let tools_checked = self.allow_review_tools && repo_scope.is_some();
            let warning = theme.warning;
            let mut scope_row = h_flex().flex_wrap().items_center().gap_2().child(
                Checkbox::new("copilot-rerun-allow-tools")
                    .label(format!("Allow read-only repo tools ({repo_label})"))
                    .checked(tools_checked)
                    .disabled(self.busy() || self.rerun_busy() || repo_scope.is_none())
                    .on_click(cx.listener(|this, checked: &bool, _, cx| {
                        this.allow_review_tools = *checked;
                        cx.notify();
                    })),
            );
            if let Some(path) = &repo_scope {
                if tools_checked {
                    scope_row = scope_row.child(
                        div()
                            .id("copilot-rerun-tools-badge")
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
                scope_row = scope_row.child(div().text_xs().text_color(muted).child(
                    "Configure a local repo root in Settings → Accounts to enable read-only repo tools.",
                ));
            }
            detail = detail.child(scope_row).child(
                div().text_xs().text_color(muted).child(
                    "Re-running a saved PR review uses the stored prompt (plus read-only local repo files if enabled) and does not re-fetch the live PR diff, so re-run outputs cannot be published directly to the PR.",
                ),
            );
        }
        detail = detail.children(self.rerun_status(cx));
        detail = detail.child(self.publication_controls(cx));
        if self.delete_confirm {
            detail = detail.child(
                v_flex()
                    .gap_2()
                    .child("Delete this saved prompt, output and linked review record?")
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Button::new("copilot-confirm-delete-result")
                                    .label("Delete saved result")
                                    .danger()
                                    .on_click(cx.listener(|this, _, _, cx| this.remove(cx))),
                            )
                            .child(
                                Button::new("copilot-keep-result")
                                    .label("Keep result")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.delete_confirm = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        if self.show_prompt {
            detail = detail.child(markdown::response(
                "copilot-saved-prompt",
                result.prompt.clone(),
            ));
        }
        let message = match result.content_state() {
            ContentState::Pending => Some("This saved request is pending."),
            ContentState::Running => Some("This saved request is marked running."),
            ContentState::Missing => Some("This completed record has no captured output."),
            ContentState::Failed => {
                Some("This saved run failed. Any captured partial answer appears below.")
            }
            ContentState::Unknown => Some("This record uses an unknown execution status."),
            ContentState::Captured => None,
        };
        if let Some(message) = message {
            detail = detail.child(div().text_color(muted).child(message));
        }
        if result.can_rerun() && result.content_state() == ContentState::Failed {
            // Electron's failed panel offers Retry under the failure message.
            detail = detail.child(
                Button::new("copilot-retry-failed-result")
                    .label("Retry")
                    .icon(IconName::RefreshCw)
                    .disabled(self.busy() || self.rerun_busy())
                    .on_click(cx.listener(|this, _, _, cx| this.rerun(cx))),
            );
        }
        if result.error.is_some() {
            detail = detail.child(
                Button::new("copilot-toggle-saved-error")
                    .label(if self.show_error {
                        "Hide saved error"
                    } else {
                        "Show saved error"
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.show_error = !this.show_error;
                        cx.notify();
                    })),
            );
        }
        if self.show_error
            && let Some(error) = &result.error
        {
            detail = detail.child(div().text_color(danger).child(error.clone()));
        }
        if let Some(answer) = &result.result {
            detail = detail.child(markdown::response("copilot-saved-answer", answer.clone()));
        }
        detail.into_any_element()
    }
}

impl Render for ResultsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let mut filters = h_flex().flex_wrap().gap_2();
        for (index, (label, filter)) in [
            ("All", HistoryFilter::All),
            ("Pending", HistoryFilter::Status(Status::Pending)),
            ("Running", HistoryFilter::Status(Status::Running)),
            ("Completed", HistoryFilter::Status(Status::Completed)),
            ("Failed", HistoryFilter::Status(Status::Failed)),
            ("PR reviews", HistoryFilter::Category("pr-review".into())),
        ]
        .into_iter()
        .enumerate()
        {
            let selected = self.filter == filter;
            filters = filters.child(
                Button::new(("copilot-result-filter", index))
                    .label(label)
                    .selected(selected)
                    .disabled(self.busy())
                    .on_click(cx.listener(move |this, _, _, cx| this.filter(filter.clone(), cx))),
            );
        }
        let paging = h_flex()
            .flex_wrap()
            .items_center()
            .gap_2()
            .child(
                Button::new("copilot-results-newest")
                    .label("Refresh")
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| this.load(true, cx))),
            )
            .children((!self.done && self.next.is_some()).then(|| {
                Button::new("copilot-results-older")
                    .label("Load more")
                    .disabled(self.busy())
                    .on_click(cx.listener(|this, _, _, cx| this.load(false, cx)))
            }))
            .child(div().text_color(muted).child(if self.done {
                format!(
                    "{} {}",
                    self.rows.len(),
                    if self.rows.len() == 1 {
                        "result"
                    } else {
                        "results"
                    }
                )
            } else {
                format!("{} results loaded", self.rows.len())
            }));
        let mut list = v_flex()
            .id("copilot-results-list")
            .w(zpx(260.0))
            .flex_shrink_0()
            .min_h_0()
            .gap_1()
            .overflow_y_scroll();
        if self.list_loading {
            list = list.child("Loading saved results…");
        }
        for (index, row) in self.rows.iter().enumerate() {
            let id = row.id.clone();
            let row_title = match row.review_title() {
                Some(title) if !title.trim().is_empty() => format!("PR Review: {title}"),
                _ => row.prompt_preview.clone(),
            };
            let mut meta_parts = Vec::new();
            if let Some(category) = row.category_label.as_deref().filter(|c| !c.is_empty()) {
                meta_parts.push(category.to_owned());
            }
            if let Some(model) = row.model_label.as_deref().filter(|m| !m.is_empty()) {
                meta_parts.push(model.to_owned());
            }
            if let Some(ms) = row.duration.filter(|ms| ms.is_finite() && *ms >= 0.0) {
                meta_parts.push(buddy_core::format::duration(ms));
            }
            if let Ok(ts) = jiff::Timestamp::from_millisecond(row.created_at as i64) {
                meta_parts.push(
                    ts.to_zoned_datetime(jiff::tz::TimeZone::system())
                        .strftime("%m-%d %H:%M")
                        .to_string(),
                );
            }
            let mut line = h_flex().w_full().items_start().gap_1().child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        Button::new(("copilot-saved-row", index))
                            .label(format!("{}: {row_title}", status_label(row.status)))
                            .w_full()
                            .selected(self.selected_id.as_deref() == Some(&row.id))
                            .disabled(self.busy())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                crate::view_activity::record(cx);
                                this.open(id.clone(), cx);
                            })),
                    )
                    .children((!meta_parts.is_empty()).then(|| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .pl_1()
                            .child(meta_parts.join(" · "))
                    })),
            );
            if let Some(url) = row.pull_request_url() {
                // Electron's row action: an external-link icon titled "Open PR".
                // Opening the PR leaves the selected result unchanged.
                let url = url.to_string();
                line = line.child(
                    Button::new(("copilot-saved-row-open-pr", index))
                        .icon(IconName::ExternalLink)
                        .ghost()
                        .tooltip("Open PR")
                        .accessibility_label("Open PR")
                        .on_click(move |_, _, cx| cx.open_url(&url)),
                );
            }
            list = list.child(line);
        }
        if self.initialized
            && self.rows.is_empty()
            && !self.list_loading
            && self.list_error.is_none()
        {
            list = list.child(
                div()
                    .text_color(muted)
                    .child("No saved results. Choose Run and save in Chat to capture an answer."),
            );
        }
        let mut view = v_flex()
            .size_full()
            .gap_3()
            .child(filters)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        div()
                            .w(zpx(200.0))
                            .child(Input::new(&self.category).disabled(self.busy())),
                    )
                    .child(
                        Button::new("copilot-apply-category")
                            .label("Filter category")
                            .disabled(self.busy())
                            .on_click(cx.listener(|this, _, _, cx| {
                                let category = this.category.read(cx).value().trim().to_string();
                                this.filter(
                                    if category.is_empty() {
                                        HistoryFilter::All
                                    } else {
                                        HistoryFilter::Category(category)
                                    },
                                    cx,
                                );
                            })),
                    ),
            )
            .child(paging)
            .child(
                h_flex()
                    .flex_1()
                    .min_h_0()
                    // Centering an intrinsically tall detail pane paints it over the filters.
                    .items_stretch()
                    .overflow_hidden()
                    .gap_4()
                    .child(list)
                    .child(self.detail(cx)),
            );
        if let Some(error) = &self.list_error {
            view = view.child(div().text_color(danger).child(error.clone()));
        }
        if self.skipped > 0 {
            view = view.child(div().text_color(muted).child(format!(
                "{} unsupported saved records were omitted from this page.",
                self.skipped
            )));
        }
        if let Some(notice) = &self.notice {
            view = view.child(div().text_color(muted).child(notice.clone()));
        }
        view
    }
}

fn preview_label(text: &str, max_chars: usize) -> String {
    let first_line = text.lines().next().unwrap_or("").trim();
    let count = first_line.chars().count();
    if count <= max_chars {
        first_line.to_string()
    } else {
        let prefix: String = first_line
            .chars()
            .take(max_chars.saturating_sub(1))
            .collect();
        format!("{prefix}…")
    }
}

impl ResultsView {
    fn tab_label_for(&self, id: &str) -> String {
        if let Some(selected) = self.selected.as_ref().filter(|r| r.id == id) {
            let trimmed = selected.prompt.trim();
            if !trimmed.is_empty() {
                return format!("Result: {}", preview_label(trimmed, 28));
            }
        }
        if let Some(row) = self.rows.iter().find(|r| r.id == id) {
            let trimmed = row.prompt_preview.trim();
            if !trimmed.is_empty() {
                return format!("Result: {}", preview_label(trimmed, 28));
            }
        }
        format!("Result: {id}")
    }

    pub(super) fn destination(
        &self,
        entity: Entity<Self>,
    ) -> crate::shell::navigation::Destination {
        let id = self
            .selected_id
            .clone()
            .or_else(|| self.pending_open.clone());
        let mut d =
            crate::shell::navigation::Destination::section(Some(crate::app::Section::Copilot));
        d.key = id
            .as_ref()
            .map(|id| format!("copilot:result:{id}"))
            .unwrap_or_else(|| "copilot:results".into());
        d.label = id
            .as_ref()
            .map(|id| self.tab_label_for(id))
            .unwrap_or_else(|| "Copilot: Saved results".into());
        d.restore = std::rc::Rc::new(move |_, cx| {
            entity.update(cx, |view, cx| {
                if let Some(id) = &id {
                    view.inspect(id.clone(), cx);
                } else {
                    view.detail_ticket = uuid::Uuid::new_v4();
                    view.detail_loading = false;
                    view.pending_open = None;
                    view.selected_id = None;
                    view.selected = None;
                    cx.notify();
                }
            })
        });
        d
    }
}
