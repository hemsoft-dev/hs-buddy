//! Native Ralph loops: launch the bundled agent-loop scripts and follow their runs.
//!
//! Runs live in files owned by each loop's detached host (`buddy_core::ralph`). This view
//! only reads them on a timer and writes launch and stop requests, so closing or
//! reopening Buddy never starts, stops or duplicates a loop.
mod form;
mod render;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use buddy_core::ralph::{
    binding::GitHubBinding,
    launch::{Launch, Script},
    scripts::{Catalog, Scripts, Template},
    store::{Run, Store},
};
use form::Form;
use gpui_kit::{Context, IntoElement, ScrollHandle, Window};

const POLL: Duration = Duration::from_millis(1000);

/// A launch prepared from a GitHub pull request or issue, opened in the form for review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
    /// Immutable GitHub repository identity the loop stays bound to across edits and retries.
    pub binding: GitHubBinding,
    pub script: Script,
    /// The local clone, when the account has a repository root.
    pub repository: Option<PathBuf>,
    pub pr_number: Option<u32>,
    pub branch: String,
    pub prompt: String,
    /// The account the GitHub view was showing; the loop's GitHub work runs as it.
    pub account: Option<String>,
}

impl Handoff {
    pub fn pull_request(
        binding: GitHubBinding,
        number: u64,
        repository: Option<PathBuf>,
        account: Option<String>,
    ) -> Self {
        Self {
            binding,
            script: Script::Pr,
            repository,
            pr_number: u32::try_from(number).ok(),
            branch: String::new(),
            prompt: String::new(),
            account,
        }
    }

    /// Electron's issue handoff: a `fix/issue-N` branch and a prompt quoting the issue.
    pub fn issue(
        binding: GitHubBinding,
        number: u64,
        title: &str,
        body: &str,
        repository: Option<PathBuf>,
        account: Option<String>,
    ) -> Self {
        let body = if body.trim().is_empty() {
            "(no description provided)"
        } else {
            body
        };
        Self {
            binding,
            script: Script::Ralph,
            repository,
            pr_number: None,
            branch: format!("fix/issue-{number}"),
            prompt: format!(
                "Fix GitHub Issue #{number}: {title}\n\n{body}\n\nImplement the fix, run tests, and commit your changes."
            ),
            account,
        }
    }
}

/// Resolve the local clone directory for `owner/name`, preferring the selected
/// account's configured `repoRoot` and probing Electron's standard clone roots
/// and git-remote-verified `~/.agents/<name>`.
pub fn local_repository(
    accounts: &[buddy_core::config::GitHubAccount],
    owner: &str,
    name: &str,
    username: Option<&str>,
) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    local_repository_with_home(accounts, owner, name, username, home.as_deref())
}

pub(crate) fn local_repository_with_home(
    accounts: &[buddy_core::config::GitHubAccount],
    owner: &str,
    name: &str,
    username: Option<&str>,
    home: Option<&std::path::Path>,
) -> Option<PathBuf> {
    let root = |account: &buddy_core::config::GitHubAccount| {
        account
            .repo_root
            .as_deref()
            .filter(|root| !root.trim().is_empty())
            .map(PathBuf::from)
    };
    let organization =
        |account: &&buddy_core::config::GitHubAccount| account.org.eq_ignore_ascii_case(owner);
    // Two accounts can share an organization: the selected account's own root decides.
    let selected = username.and_then(|username| {
        accounts
            .iter()
            .filter(organization)
            .find(|account| account.username.eq_ignore_ascii_case(username))
    });
    let configured_root = match selected {
        Some(account) => root(account),
        None => accounts.iter().filter(organization).find_map(root),
    };
    buddy_core::terminal::resolve_repository_path(
        owner,
        name,
        configured_root.as_deref(),
        home,
        &[],
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Dashboard,
    Launch,
    Detail(String),
}

pub struct RalphView {
    script_columns: u16,
    expanded: [bool; 3],
    /// Auto-expands the Runs sidebar section once when runs first appear.
    auto_expanded_runs: bool,
    store: Option<Arc<Mutex<Store>>>,
    /// `native-ralph/runs`, for showing log paths without locking the store.
    runs_root: Option<PathBuf>,
    /// Prepared scripts root, used to inspect repo-local template overrides.
    scripts_root: Option<PathBuf>,
    executable: Option<PathBuf>,
    catalog: Option<Catalog>,
    templates: Vec<Template>,
    runs: Vec<Run>,
    loaded: bool,
    page: Page,
    form: Option<Form>,
    /// Unsaved launch drafts preserved per script when switching between scripts.
    drafts: Vec<Form>,
    /// The open run's last log lines, and whether earlier lines were left out.
    output: (Vec<String>, bool),
    log_scroll: ScrollHandle,
    /// A run whose Stop button was pressed once and awaits confirmation.
    stop_confirm: Option<String>,
    busy: bool,
    /// Stop runs independently of launch/retry preparation so active loops stay stoppable.
    stopping: bool,
    error: Option<String>,
    notice: Option<String>,
    /// The run a notice is about; the notice goes once that run is no longer active.
    notice_run: Option<String>,
    /// A GitHub handoff that arrived before the scripts loaded; opened once they have.
    pending_handoff: Option<Handoff>,
    /// Why the scripts could not be prepared; launching stays unavailable.
    catalog_error: Option<String>,
    /// Whether the Ralph section is shown. Runs and logs are read only then.
    active: bool,
    /// A read of the run store is in flight.
    refreshing: bool,
    /// Another refresh was asked for while one was in flight.
    refresh_again: bool,
    /// Wall-clock minute (`now_ms / 60_000`) of the last relative-time redraw.
    last_time_tick_min: i64,
}

impl RalphView {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(POLL).await;
                let polled = this.update(cx, |this, cx| {
                    if this.active {
                        this.refresh(cx);
                    }
                });
                if polled.is_err() {
                    break;
                }
            }
        })
        .detach();
        Self {
            script_columns: 1,
            expanded: [false, true, false],
            auto_expanded_runs: false,
            store: None,
            runs_root: None,
            scripts_root: None,
            executable: std::env::current_exe().ok(),
            catalog: None,
            templates: vec![],
            runs: vec![],
            loaded: false,
            page: Page::Dashboard,
            form: None,
            drafts: Vec::new(),
            output: (vec![], false),
            log_scroll: ScrollHandle::new(),
            stop_confirm: None,
            busy: false,
            stopping: false,
            error: None,
            notice: None,
            notice_run: None,
            pending_handoff: None,
            catalog_error: None,
            active: true,
            refreshing: false,
            refresh_again: false,
            last_time_tick_min: buddy_core::ralph::store::now_ms() / 60_000,
        }
    }

    /// The app shows or hides the Ralph section. Hidden, the view stops reading run
    /// folders and logs; shown again, it reads them at once.
    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        let entering = active && !self.active;
        self.active = active;
        if entering {
            self.refresh(cx);
        }
    }

    /// Called at app startup. Reads runs and the script catalog; never starts a loop.
    pub fn start(&mut self, cx: &mut Context<Self>) {
        if self.store.is_some() {
            return;
        }
        match buddy_core::config::config_path()
            .map_err(|_| "The configuration profile is unavailable.".to_string())
            .and_then(|config| Store::open(&config))
        {
            Ok(store) => self.attach(store, cx),
            Err(error) => {
                self.error = Some(format!("Ralph loops are unavailable: {error}"));
                cx.notify();
            }
        }
    }

    pub(super) fn attach(&mut self, store: Store, cx: &mut Context<Self>) {
        let root = store.root().to_path_buf();
        self.runs_root = Some(root.join("runs"));
        self.store = Some(Arc::new(Mutex::new(store)));
        let task = cx.background_executor().spawn(async move {
            Scripts::prepare(&root).and_then(|scripts| {
                let catalog = scripts.catalog()?;
                let templates = scripts.templates();
                Ok((scripts.root().to_path_buf(), catalog, templates))
            })
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok((scripts_root, catalog, templates)) => {
                        this.scripts_root = Some(scripts_root);
                        this.catalog = Some(catalog);
                        this.templates = templates;
                    }
                    Err(error) => {
                        this.catalog_error = Some(error.clone());
                        this.error = Some(error);
                    }
                }
                cx.notify();
            });
        })
        .detach();
        self.refresh(cx);
    }

    fn detail_id(&self) -> Option<String> {
        match &self.page {
            Page::Detail(id) => Some(id.clone()),
            _ => None,
        }
    }

    /// Re-reads runs (and the open run's log) off the UI thread; redraws only on change.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let Some(store) = self.store.clone() else {
            return;
        };
        // One read at a time: a slow store would otherwise queue a read per tick. A refresh
        // asked for meanwhile runs once the current one lands.
        if self.refreshing {
            self.refresh_again = true;
            return;
        }
        self.refreshing = true;
        let detail = self.detail_id();
        let task = cx.background_executor().spawn(async move {
            let mut store = store.lock().unwrap_or_else(|error| error.into_inner());
            let runs = store.runs();
            // Tagged with its run: the page may show another run by the time this lands.
            let output = detail.map(|id| {
                let lines = store.output(&id);
                (id, lines)
            });
            (runs, output)
        });
        cx.spawn(async move |this, cx| {
            let (runs, output) = task.await;
            let _ = this.update(cx, |this, cx| {
                this.refreshing = false;
                this.apply(runs, output, cx);
                if std::mem::take(&mut this.refresh_again) {
                    this.refresh(cx);
                }
            });
        })
        .detach();
    }

    fn apply(
        &mut self,
        runs: Vec<Run>,
        output: Option<(String, (Vec<String>, bool))>,
        cx: &mut Context<Self>,
    ) {
        let mut changed = !self.loaded || runs != self.runs;
        self.loaded = true;
        self.runs = runs;
        if !self.runs.is_empty() && !self.auto_expanded_runs {
            self.auto_expanded_runs = true;
            self.expanded[2] = true;
            changed = true;
        }
        let output = output
            .filter(|(id, _)| self.detail_id().as_ref() == Some(id))
            .map(|(_, output)| output);
        if let Some(output) = output
            && output != self.output
        {
            let grew =
                output.0.len() != self.output.0.len() || output.0.last() != self.output.0.last();
            self.output = output;
            if grew {
                // New lines arrive at the end; keep them in view.
                self.log_scroll.scroll_to_bottom();
            }
            changed = true;
        }
        if let Some(id) = &self.stop_confirm
            && !self.run(id).is_some_and(|run| run.state.is_active())
        {
            self.stop_confirm = None;
            changed = true;
        }
        // "Loop started" and "Stop requested" describe a moment; the state label takes over.
        if let Some(id) = &self.notice_run
            && !self.run(id).is_some_and(|run| run.state.is_active())
        {
            self.notice = None;
            self.notice_run = None;
            changed = true;
        }
        // Durations of active runs advance every tick, and recent-run relative
        // times (`just now`, `5m ago`) refresh once per minute while idle.
        let minute = buddy_core::ralph::store::now_ms() / 60_000;
        let minute_advanced = !self.runs.is_empty() && minute != self.last_time_tick_min;
        if minute_advanced {
            self.last_time_tick_min = minute;
        }
        if changed || minute_advanced || self.runs.iter().any(|run| run.state.is_active()) {
            cx.notify();
        }
    }

    pub(super) fn run(&self, id: &str) -> Option<&Run> {
        self.runs.iter().find(|run| run.request.id == id)
    }

    fn stash_active_form(&mut self) {
        if let Some(previous) = self.form.take() {
            self.drafts.retain(|draft| draft.script != previous.script);
            self.drafts.push(previous);
        }
    }

    fn open_detail(&mut self, id: String, cx: &mut Context<Self>) {
        self.stash_active_form();
        self.page = Page::Detail(id);
        self.output = (vec![], false);
        self.stop_confirm = None;
        self.error = None;
        self.notice = None;
        self.notice_run = None;
        self.refresh(cx);
        cx.notify();
    }

    fn open_dashboard(&mut self, cx: &mut Context<Self>) {
        self.stash_active_form();
        self.page = Page::Dashboard;
        self.stop_confirm = None;
        self.error = None;
        self.notice = None;
        self.notice_run = None;
        cx.notify();
    }

    fn close_launch(&mut self, cx: &mut Context<Self>) {
        if let Some(active) = self.form.take() {
            self.drafts.retain(|draft| draft.script != active.script);
        }
        self.page = Page::Dashboard;
        self.stop_confirm = None;
        self.error = None;
        self.notice = None;
        self.notice_run = None;
        cx.notify();
    }

    fn open_launch(&mut self, form: Form, cx: &mut Context<Self>) {
        if let Some(previous) = self.form.take()
            && previous.script != form.script
        {
            self.drafts.retain(|draft| draft.script != previous.script);
            self.drafts.push(previous);
        }
        self.drafts.retain(|draft| draft.script != form.script);
        self.form = Some(form);
        self.page = Page::Launch;
        self.error = None;
        self.notice = None;
        cx.notify();
    }

    /// Opens the form filled from a GitHub handoff. Nothing starts until Launch.
    pub fn open_handoff(&mut self, handoff: Handoff, window: &mut Window, cx: &mut Context<Self>) {
        if let (None, Some(failure)) = (&self.catalog, &self.catalog_error) {
            // The scripts failed to load; keep that reason in view.
            self.error = Some(failure.clone());
            cx.notify();
            return;
        }
        if self.catalog.is_none() {
            self.pending_handoff = Some(handoff);
            self.notice =
                Some("Loading the Ralph scripts. The form opens when they are ready.".into());
            cx.notify();
            return;
        }
        // A handoff names one GitHub repository. Without its local clone the
        // field stays empty: the last run's checkout may be another
        // repository, and a loop launched there would work on the wrong code.
        let launch = Launch {
            repository: handoff.repository.unwrap_or_default(),
            script: handoff.script.clone(),
            pr_number: handoff.pr_number,
            branch: handoff.branch,
            prompt: handoff.prompt,
            auto_approve: handoff.script == Script::Pr,
            account: handoff.account,
            github_binding: Some(handoff.binding),
            ..Launch::default()
        };
        self.new_form(handoff.script, Some(&launch), window, cx);
    }

    /// The most recent run's repository, as a starting point for the next launch.
    fn last_repository(&self) -> String {
        self.runs
            .first()
            .map(|run| run.request.launch.repository.display().to_string())
            .unwrap_or_default()
    }

    /// Runs `work` off the UI thread with shared store access; `work` locks `store`
    /// only for brief local state reads/writes, never while waiting on network lookups.
    fn operate_unlocked(
        &mut self,
        work: impl FnOnce(Arc<Mutex<Store>>, &std::path::Path) -> Result<Option<String>, String>
        + Send
        + 'static,
        notice: &'static str,
        subject: Option<String>,
        launched_script: Option<Script>,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        let (Some(store), Some(executable)) = (self.store.clone(), self.executable.clone()) else {
            self.error = Some("Ralph loops are unavailable in this session.".into());
            cx.notify();
            return;
        };
        self.busy = true;
        self.error = None;
        self.notice = None;
        cx.notify();
        let task = cx
            .background_executor()
            .spawn(async move { work(store, &executable) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Some(id)) => {
                        if let Some(script) = launched_script {
                            if this.form.as_ref().is_some_and(|form| form.script == script) {
                                this.form = None;
                            }
                            this.drafts.retain(|draft| draft.script != script);
                        }
                        crate::view_activity::record(cx);
                        this.open_detail(id.clone(), cx);
                        this.notice = Some(notice.into());
                        this.notice_run = Some(id);
                    }
                    Ok(None) => {
                        this.notice = Some(notice.into());
                        this.notice_run = subject;
                    }
                    Err(error) => this.error = Some(error),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn launch(&mut self, cx: &mut Context<Self>) {
        let Some(form) = &self.form else {
            return;
        };
        match form.launch(cx) {
            Ok(launch) => self.start_run(launch, cx),
            Err(error) => {
                self.error = Some(error);
                cx.notify();
            }
        }
    }

    fn start_run(&mut self, launch: Launch, cx: &mut Context<Self>) {
        let launched_script = launch.script.clone();
        self.operate_unlocked(
            move |store, executable| {
                let root = {
                    let guard = store.lock().unwrap_or_else(|error| error.into_inner());
                    guard.root().to_path_buf()
                };
                // Prepare (including bounded GitHub identity verification) runs off-lock.
                let prepared = buddy_core::ralph::prepare(&root, launch)?;
                let mut guard = store.lock().unwrap_or_else(|error| error.into_inner());
                buddy_core::ralph::start_prepared(&mut guard, executable, prepared, None).map(Some)
            },
            "Loop started. It keeps running if Buddy closes.",
            None,
            Some(launched_script),
            cx,
        );
    }

    fn retry(&mut self, id: String, cx: &mut Context<Self>) {
        self.operate_unlocked(
            move |store, executable| {
                let (root, launch) = {
                    let mut guard = store.lock().unwrap_or_else(|error| error.into_inner());
                    let run = guard.run(&id).ok_or("This run no longer exists.")?;
                    if run.state.is_active() {
                        return Err("This run is still active. Stop it before retrying.".into());
                    }
                    (guard.root().to_path_buf(), run.request.launch)
                };
                // Re-resolve immutable repository binding off-lock.
                let prepared = buddy_core::ralph::prepare(&root, launch)?;
                let mut guard = store.lock().unwrap_or_else(|error| error.into_inner());
                let run = guard.run(&id).ok_or("This run no longer exists.")?;
                if run.state.is_active() {
                    return Err("This run is still active. Stop it before retrying.".into());
                }
                buddy_core::ralph::start_prepared(&mut guard, executable, prepared, Some(id))
                    .map(Some)
            },
            "Started again as a new run.",
            None,
            None,
            cx,
        );
    }

    fn stop(&mut self, id: String, cx: &mut Context<Self>) {
        self.stop_confirm = None;
        if self.stopping {
            return;
        }
        let Some(store) = self.store.clone() else {
            self.error = Some("Ralph loops are unavailable in this session.".into());
            cx.notify();
            return;
        };
        let subject = id.clone();
        self.stopping = true;
        self.error = None;
        cx.notify();
        let task = cx.background_executor().spawn(async move {
            let mut guard = store.lock().unwrap_or_else(|error| error.into_inner());
            guard.request_stop(&id)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.stopping = false;
                match result {
                    Ok(()) => {
                        this.notice = Some(
                            "Stop requested. The loop's own processes are being ended.".into(),
                        );
                        this.notice_run = Some(subject);
                    }
                    Err(error) => this.error = Some(error),
                }
                this.refresh(cx);
                cx.notify();
            });
        })
        .detach();
    }
}

impl gpui_kit::Render for RalphView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_view(window, cx)
    }
}

impl RalphView {
    pub(crate) fn destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        cx: &gpui_kit::App,
    ) -> crate::shell::navigation::Destination {
        let page = self.page.clone();
        let form = self.form.clone();
        let _ = cx;
        let key = match &page {
            Page::Launch => match &form {
                Some(form) => format!("ralph:Launch:{:?}", form.script),
                None => "ralph:Launch".into(),
            },
            _ => format!("ralph:{page:?}"),
        };
        let label = match &page {
            Page::Detail(id) => format!("Ralph: {id}"),
            Page::Launch => form
                .as_ref()
                .map(|form| {
                    format!(
                        "Launch {}",
                        form::script_name(&form.script, &self.templates)
                    )
                })
                .unwrap_or_else(|| "Launch Ralph".into()),
            Page::Dashboard => "Ralph Loops".into(),
        };
        crate::shell::navigation::Destination {
            key,
            label,
            section: Some(crate::app::Section::Ralph),
            badge: None,
            available: std::rc::Rc::new(|_| true),
            close: std::rc::Rc::new(|_| {}),
            restore: std::rc::Rc::new(move |window, cx| {
                let _ = window;
                entity.update(cx, |view, cx| match &page {
                    Page::Detail(id) => view.open_detail(id.clone(), cx),
                    Page::Dashboard => view.open_dashboard(cx),
                    Page::Launch => {
                        if let Some(form) = form.clone() {
                            view.open_launch(form, cx);
                        } else {
                            view.open_dashboard(cx);
                        }
                    }
                });
            }),
        }
    }
}
