//! Bookmarks' embedded browser: tabs of web pages beside the bookmark list.
//! What a page may do is decided in `buddy_core::browser`; the page itself
//! comes from a [`Host`], normally the operating system's engine.
//!
//! A native page is drawn above the GPUI window, so it is shown only while
//! its tab is active, the Bookmarks section is open and no GPUI overlay
//! (menu, dialog) would sit under it.

mod host;
pub(crate) mod keys;
#[cfg(target_os = "linux")]
mod linux;
mod render;
#[cfg(test)]
mod tests;
mod wry_host;

use std::cell::Cell;
use std::io::Write as _;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use buddy_core::browser::{
    self, Audit, Blocked, Checker, FixtureOrigin, Session, SystemLookup, Target, TrustedHost, Url,
};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::{
    AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity, FocusHandle, Global,
    Pixels, Window, actions,
};
use raw_window_handle::HasWindowHandle;

use crate::settings::Settings;
use host::{FindMode, Host, Page, PageConfig, PageEvent, Unavailable};

/// Appends every refusal as one JSON line, for installed-app qualification.
/// Honored only with an isolated `BUDDY_CONFIG_PATH`.
pub const AUDIT_FILE_ENV: &str = "BUDDY_BROWSER_AUDIT_FILE";

const PUMP: Duration = Duration::from_millis(16);
/// How often live pages are asked for their address. wry reports loads, not
/// same-document route changes, so those are noticed this way.
const FOLLOW: Duration = Duration::from_secs(1);
/// How long a load may run before the tab says it didn't finish. Some engines
/// (WKWebView through wry) report no failed load at all.
pub(super) const LOAD_LIMIT: Duration = Duration::from_secs(30);
pub(super) const STALLED: &str =
    "The page didn't finish loading. Try again, or open it externally.";
pub(super) const ZOOM_DELTA: f64 = 0.1;
/// The zoom every engine gives a new page.
pub(super) const ENGINE_ZOOM: f64 = 1.0;
/// Starts the notice a page tab shows when its engine refuses a zoom.
pub(super) const ZOOM_FAILED: &str = "The page couldn't be zoomed.";
pub(super) const CONTEXT: &str = "BuddyBrowser";

actions!(
    browser,
    [
        NextTab,
        PreviousTab,
        CloseTab,
        ZoomPageIn,
        ZoomPageOut,
        FindInPage,
        CloseFindBar
    ]
);

/// Electron's `handleZoomKeydown` (`BrowserTabView.tsx`): Alt+= or Alt++ zooms
/// the shown page in and Alt+- zooms it out; there is no reset key. Electron
/// listens on the whole window while a page tab is shown, so the bindings sit
/// at the app root, outside the terminal, whose shell keeps Alt keys. A page
/// that has the keyboard keeps these keys, as an Electron webview does.
pub fn init(cx: &mut App) {
    let context = Some("BuddyApp && !BuddyTerminal && !BuddyTerminalPaste");
    cx.bind_keys([
        gpui_kit::KeyBinding::new("alt-=", ZoomPageIn, context),
        gpui_kit::KeyBinding::new("alt-+", ZoomPageIn, context),
        gpui_kit::KeyBinding::new("alt-shift-=", ZoomPageIn, context),
        gpui_kit::KeyBinding::new("alt--", ZoomPageOut, context),
        crate::key_binding::binding("secondary-f", FindInPage, context, cx),
        gpui_kit::KeyBinding::new("escape", CloseFindBar, Some(CONTEXT)),
    ]);
}

/// Open GPUI overlays (menus, dialogs) that a native page would cover.
/// Whoever opens one counts it here while it is open.
#[derive(Default)]
pub struct Overlays(pub usize);

impl Global for Overlays {}

impl Overlays {
    pub fn set(open: bool, cx: &mut App) {
        let overlays = cx.default_global::<Overlays>();
        overlays.0 = if open {
            overlays.0 + 1
        } else {
            overlays.0.saturating_sub(1)
        };
    }

    fn any(cx: &App) -> bool {
        cx.try_global::<Overlays>()
            .is_some_and(|overlays| overlays.0 > 0)
    }
}

/// A reason shown above the tab's content, with an optional way out.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Notice {
    pub text: String,
    pub offer: Option<Url>,
    /// Canonical internal host offered for explicit opt-in trust ONLY when the
    /// user directly opened that internal URL (never on cross-origin redirects).
    pub trust_host: Option<String>,
}

pub(super) struct Tab {
    pub id: u64,
    /// Immutable bookmark URL that opened this tab; stays stable across
    /// redirects and in-page navigation so reopening the bookmark reuses it.
    pub origin_url: String,
    pub url: String,
    pub title: String,
    pub loading: bool,
    /// Distinguishes this tab's current load or startup from earlier/cancelled ones.
    load: u64,
    pub notice: Option<Notice>,
    events: mpsc::UnboundedSender<PageEvent>,
    page: Option<Rc<dyn Page>>,
    starting: bool,
    /// True after the user stopped startup before a page existed, preventing
    /// `sync` from auto-restarting it until they click Try again.
    stopped: bool,
    pub(super) bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    visible: bool,
    /// Single pinned internal host explicitly trusted for this tab, if any.
    pub(super) allowed_internal: Option<TrustedHost>,
    /// Prevents repeating an automatic external fallback on the same tab.
    auto_opened_external: bool,
    /// Engine-reported navigation capabilities (`wry::WebView::can_go_back` /
    /// `can_go_forward` and Windows WebView2 `HistoryChanged`).
    can_go_back: bool,
    can_go_forward: bool,
    /// The zoom the page's engine last took (`ENGINE_ZOOM` until it takes
    /// one). While it differs from the saved zoom, the page is given the
    /// saved zoom each time its tab is shown; see `catch_up_zoom`.
    pub(super) applied_zoom: f64,
    /// Why the engine refused the page's last zoom. It is kept apart from
    /// `notice`, so a refusal never replaces another notice and its offer.
    pub(super) zoom_error: Option<String>,
}

impl Tab {
    pub fn label(&self) -> &str {
        if self.title.trim().is_empty() {
            &self.url
        } else {
            &self.title
        }
    }

    pub(super) fn can_go_back(&self) -> bool {
        self.page.is_some() && self.can_go_back
    }

    pub(super) fn can_go_forward(&self) -> bool {
        self.page.is_some() && self.can_go_forward
    }

    fn sync_nav_state(&mut self) -> bool {
        let Some((back, forward)) = self.page.as_ref().and_then(|page| page.nav_state()) else {
            return false;
        };
        let changed = self.can_go_back != back || self.can_go_forward != forward;
        self.can_go_back = back;
        self.can_go_forward = forward;
        changed
    }
}

pub struct BrowserView {
    host: Rc<dyn Host>,
    checker: Arc<Checker>,
    pub(super) tabs: Vec<Tab>,
    /// `None` is the bookmark list.
    pub(super) active: Option<usize>,
    pub(super) home: Option<AnyView>,
    shown: bool,
    pub(crate) global_tabs: bool,
    /// The saved zoom: what the zoom keys and buttons set and the session
    /// keeps. Each page records the zoom it has (`Tab::applied_zoom`).
    pub(super) zoom: f64,
    /// Explicitly trusted localhost, LAN, or Tailscale hosts pinned to their
    /// approved IP addresses and persisted in session.
    pub(super) trusted_hosts: Vec<TrustedHost>,
    fixture: Option<FixtureOrigin>,
    audit: Option<PathBuf>,
    window: AnyWindowHandle,
    /// Where the session is saved; `None` when the config path is unknown.
    config_file: Option<PathBuf>,
    pumping: bool,
    following: bool,
    /// The last open was refused because `MAX_TABS` tabs are open.
    pub(super) full: bool,
    /// Cross-platform in-page Find bar state.
    pub(super) find_open: bool,
    pub(super) find_input: Entity<InputState>,
    next_id: u64,
    /// The tab shortcuts need the keyboard inside the browser. Buttons don't
    /// take focus on a click, so clicking a tab gives it to the browser.
    pub(super) focus: FocusHandle,
    /// The last frame showed the bookmark list. When a page replaces the list
    /// that had the keyboard, the browser keeps it (see `render`).
    pub(super) showed_home: bool,
}

impl BrowserView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config_file = buddy_core::config::config_path().ok();
        let profile = config_file
            .as_deref()
            .map(browser::profile_dir)
            .unwrap_or_else(|| std::env::temp_dir().join("buddy-browser-profile"));
        let host = Rc::new(wry_host::WryHost::new(profile));
        let lookup = Arc::new(SystemLookup {
            timeout: browser::LOOKUP_TIMEOUT,
        });
        let checker = Arc::new(Checker::new(lookup, FixtureOrigin::from_env()));
        Self::with_host(host, checker, config_file, window, cx)
    }

    fn with_host(
        host: Rc<dyn Host>,
        checker: Arc<Checker>,
        config_file: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fixture = checker.fixture().cloned();
        let isolated = std::env::var_os(buddy_core::config::CONFIG_PATH_ENV).is_some();
        let session = Session::load(&Settings::global(cx).config, fixture.as_ref());
        let find_input = cx.new(|cx| InputState::new(window, cx).placeholder("Find in page…"));
        cx.subscribe(&find_input, |this, _, event: &InputEvent, cx| match event {
            InputEvent::Change => this.find_in_page(FindMode::Incremental, cx),
            InputEvent::PressEnter { shift, .. } => this.find_in_page(
                if *shift {
                    FindMode::Previous
                } else {
                    FindMode::Next
                },
                cx,
            ),
            _ => {}
        })
        .detach();
        cx.observe_global::<Overlays>(|this, cx| this.sync(cx))
            .detach();
        let mut view = Self {
            host,
            checker,
            tabs: Vec::new(),
            active: None,
            home: None,
            shown: false,
            global_tabs: false,
            zoom: session.zoom,
            trusted_hosts: session.trusted_hosts,
            fixture,
            audit: isolated
                .then(|| std::env::var_os(AUDIT_FILE_ENV).map(PathBuf::from))
                .flatten(),
            window: Window::window_handle(window),
            config_file,
            pumping: false,
            following: false,
            full: false,
            find_open: false,
            find_input,
            next_id: 0,
            focus: cx.focus_handle(),
            showed_home: false,
        };
        for saved in session.tabs {
            let origin = saved.origin_url.unwrap_or_else(|| saved.url.clone());
            let allowed = view
                .trusted_host_for_direct_open(&origin)
                .or_else(|| view.trusted_host_for_direct_open(&saved.url));
            let mut tab = view.tab(origin, saved.url, saved.title, allowed, cx);
            // Restored tabs from prior sessions never auto-launch external
            // browser windows when embedded pages are unavailable (e.g. Wayland).
            tab.auto_opened_external = true;
            view.tabs.push(tab);
        }
        view.active = session.active;
        view
    }

    pub fn set_home(&mut self, home: AnyView, cx: &mut Context<Self>) {
        self.home = Some(home);
        cx.notify();
    }

    /// Called by the shell when the Bookmarks section opens or closes.
    pub fn set_active(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.shown = shown;
        self.sync(cx);
    }

    fn trusted_host_for_direct_open(&self, raw: &str) -> Option<TrustedHost> {
        let url = Url::parse(raw.trim()).ok()?;
        let host = browser::host_key(&url)?;
        self.trusted_hosts
            .iter()
            .find(|entry| entry.host == host)
            .cloned()
    }

    /// Opens `raw` in a new tab, or hands a `mailto:` link to the system.
    pub fn open(&mut self, raw: &str, title: &str, cx: &mut Context<Self>) {
        let allowed = self.trusted_host_for_direct_open(raw);
        let target = browser::classify_for_tab(raw, self.fixture.as_ref(), allowed.as_ref());
        if let Ok(Target::Web(url)) = &target
            && let Some(index) = self
                .tabs
                .iter()
                .position(|tab| tab.origin_url == url.as_str())
                .or_else(|| self.tabs.iter().position(|tab| tab.url == url.as_str()))
        {
            if !title.trim().is_empty() {
                self.tabs[index].title = title.to_owned();
            }
            self.select(Some(index), cx);
            return;
        }
        // Only `MAX_TABS` tabs are restored, so no more may be opened.
        self.full = !matches!(target, Ok(Target::External(_) | Target::Blank))
            && self.tabs.len() >= browser::MAX_TABS;
        if self.full {
            cx.notify();
            return;
        }
        match target {
            Ok(Target::External(url)) => cx.open_url(url.as_str()),
            Ok(Target::Blank) => {}
            Ok(Target::Web(url)) => {
                let url = url.to_string();
                let tab = self.tab(url.clone(), url, title.to_string(), allowed, cx);
                self.tabs.push(tab);
                self.select(Some(self.tabs.len() - 1), cx);
            }
            Err(reason) => {
                self.record(raw, &reason);
                let trust_host = matches!(reason, Blocked::Internal)
                    .then(|| browser::trustable_internal_host(raw))
                    .flatten();
                let mut tab = self.tab(
                    raw.to_string(),
                    raw.to_string(),
                    title.to_string(),
                    None,
                    cx,
                );
                tab.notice = Some(Notice {
                    text: reason.to_string(),
                    offer: None,
                    trust_host,
                });
                self.tabs.push(tab);
                self.select(Some(self.tabs.len() - 1), cx);
            }
        }
        self.save(cx);
    }

    fn tab(
        &mut self,
        origin_url: String,
        url: String,
        title: String,
        allowed_internal: Option<TrustedHost>,
        cx: &mut Context<Self>,
    ) -> Tab {
        self.next_id += 1;
        let id = self.next_id;
        let window = self.window;
        let (events, mut receiver) = mpsc::unbounded();
        cx.spawn(async move |this, cx| {
            while let Some(event) = receiver.next().await {
                if let PageEvent::Shortcut(keystroke) = event {
                    let forward = this
                        .update(cx, |this, _| {
                            this.shown && this.active_tab().is_some_and(|tab| tab.id == id)
                        })
                        .unwrap_or(false);
                    if forward {
                        let _ = window.update(cx, |_, window, cx| {
                            let _ = this.update(cx, |this, cx| {
                                if let Some(page) =
                                    this.active_tab().and_then(|tab| tab.page.as_ref())
                                {
                                    page.focus_parent();
                                }
                                this.focus.focus(window, cx);
                            });
                            window.dispatch_event(
                                gpui_kit::PlatformInput::KeyDown(gpui_kit::KeyDownEvent {
                                    keystroke,
                                    is_held: false,
                                    prefer_character_input: false,
                                }),
                                cx,
                            );
                        });
                    }
                    continue;
                }
                if this
                    .update(cx, |this, cx| this.page_event(id, event, cx))
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Tab {
            id,
            origin_url,
            url,
            title,
            loading: false,
            load: 0,
            notice: None,
            events,
            page: None,
            starting: false,
            stopped: false,
            bounds: Rc::default(),
            visible: false,
            allowed_internal,
            auto_opened_external: false,
            can_go_back: false,
            can_go_forward: false,
            applied_zoom: ENGINE_ZOOM,
            zoom_error: None,
        }
    }

    pub(super) fn select(&mut self, active: Option<usize>, cx: &mut Context<Self>) {
        self.active = active.filter(|index| *index < self.tabs.len());
        if self.active.is_none() {
            self.find_open = false;
        }
        self.save(cx);
        self.sync(cx);
    }

    pub(super) fn close(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.tabs.len() {
            return;
        }
        let tab = self.tabs.remove(index);
        self.full = false;
        if let Some(page) = &tab.page {
            page.set_visible(false);
        }
        self.active = match self.active {
            Some(active) if active == index => {
                (!self.tabs.is_empty()).then(|| index.min(self.tabs.len() - 1))
            }
            Some(active) if active > index => Some(active - 1),
            other => other,
        };
        self.save(cx);
        self.sync(cx);
    }

    pub(super) fn active_tab(&self) -> Option<&Tab> {
        self.active.and_then(|index| self.tabs.get(index))
    }

    fn index_of(&self, id: u64) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    /// Shows exactly the page that should be on screen, and starts the
    /// active tab's page the first time it is needed.
    fn sync(&mut self, cx: &mut Context<Self>) {
        self.catch_up_zoom();
        let showing = self.shown && !Overlays::any(cx);
        for (index, tab) in self.tabs.iter_mut().enumerate() {
            let visible = showing
                && self.active == Some(index)
                && tab.bounds.get().is_some()
                && tab.page.is_some();
            if tab.visible != visible {
                tab.visible = visible;
                if let Some(page) = &tab.page {
                    if !visible {
                        page.focus_parent();
                    }
                    page.set_visible(visible);
                }
            }
        }
        if self.shown
            && let Some(tab) = self.active_tab()
            && tab.page.is_none()
            && !tab.starting
            && !tab.stopped
            && tab.notice.is_none()
            // An engine that wants its page created on screen waits for the
            // tab's first layout (a frame): before it, a new tab has no area,
            // so its page was still created hidden, and stayed black (#875).
            && (tab.bounds.get().is_some() || !self.host.shows_at_creation())
            && let Ok(Target::Web(url)) = browser::classify_for_tab(
                &tab.url,
                self.fixture.as_ref(),
                tab.allowed_internal.as_ref(),
            )
        {
            let id = tab.id;
            self.check(id, url, cx);
        }
        cx.notify();
    }

    /// Resolves `url` off the UI thread before the app loads it. The verdict
    /// is cached, so the engine's own check of the same load is instant.
    fn check(&mut self, id: u64, url: Url, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let tab = &mut self.tabs[index];
        tab.starting = tab.page.is_none();
        tab.loading = true;
        let allowed = tab.allowed_internal.clone();
        let load = self.watch_load(id, cx);
        let checker = self.checker.clone();
        let target = url.clone();
        let result = cx
            .background_executor()
            .spawn(async move { checker.check_for_tab(&target, allowed.as_ref()) });
        cx.spawn(async move |this, cx| {
            let result = result.await;
            let _ = this.update(cx, |this, cx| this.checked(id, load, url, result, cx));
        })
        .detach();
    }

    fn checked(
        &mut self,
        id: u64,
        load: u64,
        url: Url,
        result: Result<(), Blocked>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let tab = &mut self.tabs[index];
        if tab.load != load {
            // Cancelled by Stop or superseded by a newer load.
            return;
        }
        match result {
            Ok(()) => {
                tab.notice = None;
                tab.url = url.to_string();
                match tab.page.clone() {
                    Some(page) => page.load(&url),
                    None => self.start_page(id, load, url, cx),
                }
            }
            Err(reason) => {
                tab.starting = false;
                self.refuse(id, url.as_str(), reason, cx);
            }
        }
        cx.notify();
    }

    /// Engines pump the message loop while starting, so the page is built
    /// from a task, outside any GPUI update.
    fn start_page(&mut self, id: u64, load: u64, url: Url, cx: &mut Context<Self>) {
        let host = self.host.clone();
        let window = self.window;
        cx.spawn(async move |this, cx| {
            let parent = window
                .update(cx, |_, window, _| {
                    <Window as HasWindowHandle>::window_handle(window)
                        .ok()
                        .map(|handle| handle.as_raw())
                })
                .ok()
                .flatten();
            let Ok(Some(config)) = this.update(cx, |this, cx| this.page_config(id, load, url, cx))
            else {
                return;
            };
            let visible = config.visible;
            let result = host.create(parent, config);
            let _ = this.update(cx, |this, cx| {
                this.page_started(id, load, result, visible, cx)
            });
        })
        .detach();
    }

    fn page_config(&self, id: u64, load: u64, url: Url, cx: &App) -> Option<PageConfig> {
        let index = self.index_of(id)?;
        let tab = &self.tabs[index];
        if tab.load != load {
            return None;
        }
        // The same test `sync` applies, before the page exists.
        let visible = self.host.shows_at_creation()
            && self.shown
            && !Overlays::any(cx)
            && self.active == Some(index)
            && tab.bounds.get().is_some();
        Some(PageConfig {
            url,
            bounds: tab.bounds.get().unwrap_or_default(),
            checker: self.checker.clone(),
            allowed_internal: tab.allowed_internal.clone(),
            events: tab.events.clone(),
            visible,
            shortcuts: keys::claimed(cx),
        })
    }

    /// `visible` is whether the page was created on screen; `sync` then
    /// hides it if its tab stopped showing while the engine started.
    fn page_started(
        &mut self,
        id: u64,
        load: u64,
        result: Result<Rc<dyn Page>, Unavailable>,
        visible: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(id) else {
            // Closed while starting: the page is dropped here.
            if let Ok(page) = result {
                page.set_visible(false);
            }
            return;
        };
        let tab = &mut self.tabs[index];
        if tab.load != load {
            // Startup was cancelled by Stop or superseded; discard the late page.
            if let Ok(page) = result {
                page.set_visible(false);
            }
            return;
        }
        tab.starting = false;
        match result {
            // A page that arrives after one is installed is dropped, never swapped in.
            Ok(page) if tab.page.is_some() => {
                page.set_visible(false);
            }
            Ok(page) => {
                if let Some(bounds) = tab.bounds.get() {
                    page.set_bounds(bounds);
                }
                tab.visible = visible;
                tab.page = Some(page);
                tab.applied_zoom = ENGINE_ZOOM;
                tab.zoom_error = None;
                tab.sync_nav_state();
                self.start_pump(cx);
                self.start_following(cx);
            }
            Err(unavailable) => {
                let offer = match browser::classify_for_tab(
                    &tab.url,
                    self.fixture.as_ref(),
                    tab.allowed_internal.as_ref(),
                ) {
                    Ok(Target::Web(url)) => Some(url),
                    _ => None,
                };
                tab.loading = false;
                let text = if unavailable.auto_open_external {
                    if let Some(url) = &offer
                        && !tab.auto_opened_external
                    {
                        tab.auto_opened_external = true;
                        cx.open_url(url.as_str());
                        format!("Opened in your external browser. {unavailable}")
                    } else {
                        format!("{unavailable} Use Open externally to open it.")
                    }
                } else {
                    format!("{unavailable} Open it externally instead.")
                };
                tab.notice = Some(Notice {
                    text,
                    offer,
                    trust_host: None,
                });
            }
        }
        self.sync(cx);
    }

    fn start_pump(&mut self, cx: &mut Context<Self>) {
        if self.pumping || !self.host.needs_pump() {
            return;
        }
        self.pumping = true;
        #[cfg(target_os = "linux")]
        let window = self.window;
        let host = self.host.clone();
        cx.spawn(async move |this, cx| {
            loop {
                host.pump();
                #[cfg(target_os = "linux")]
                let _ = window.update(cx, |_, window, cx| linux::dispatch_page_leave(window, cx));
                cx.background_executor().timer(PUMP).await;
                // Stop once no page is left; the next page restarts it.
                let pages = this.update(cx, |this, _| {
                    let any = this.tabs.iter().any(|tab| tab.page.is_some());
                    this.pumping = any;
                    any
                });
                if !matches!(pages, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    /// Ends a load that hasn't finished within `LOAD_LIMIT` with a notice
    /// and an offer to open the page in the browser. A newer load, or a
    /// finished one, makes the timer moot.
    fn watch_load(&mut self, id: u64, cx: &mut Context<Self>) -> u64 {
        let Some(index) = self.index_of(id) else {
            return 0;
        };
        let tab = &mut self.tabs[index];
        tab.load += 1;
        let load = tab.load;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOAD_LIMIT).await;
            let _ = this.update(cx, |this, cx| {
                let Some(index) = this.index_of(id) else {
                    return;
                };
                let tab = &mut this.tabs[index];
                if tab.load == load && tab.loading {
                    tab.loading = false;
                    tab.starting = false;
                    tab.notice = Some(Notice {
                        text: STALLED.into(),
                        offer: Url::parse(&tab.url).ok(),
                        trust_host: None,
                    });
                    cx.notify();
                }
            });
        })
        .detach();
        load
    }

    /// Reads every live page's address each second and keeps the tab (and
    /// the saved session) on it. Stops when no page is left.
    fn start_following(&mut self, cx: &mut Context<Self>) {
        if self.following {
            return;
        }
        self.following = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(FOLLOW).await;
                let pages = this.update(cx, |this, cx| {
                    this.follow_urls(cx);
                    let any = this.tabs.iter().any(|tab| tab.page.is_some());
                    this.following = any;
                    any
                });
                if !matches!(pages, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
    }

    pub(super) fn follow_urls(&mut self, cx: &mut Context<Self>) {
        let mut url_changed = false;
        let mut nav_changed = false;
        for tab in &mut self.tabs {
            if tab.sync_nav_state() {
                nav_changed = true;
            }
            let Some(current) = tab.page.as_ref().and_then(|page| page.url()) else {
                continue;
            };
            if current != tab.url
                && matches!(
                    browser::classify_for_tab(
                        &current,
                        self.fixture.as_ref(),
                        tab.allowed_internal.as_ref()
                    ),
                    Ok(Target::Web(_))
                )
            {
                tab.url = current;
                url_changed = true;
            }
        }
        if url_changed {
            self.save(cx);
        }
        if url_changed || nav_changed {
            cx.notify();
        }
    }

    pub(super) fn page_event(&mut self, id: u64, event: PageEvent, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        match event {
            PageEvent::Loading(raw) => {
                self.watch_load(id, cx);
                let tab = &mut self.tabs[index];
                tab.loading = true;
                tab.sync_nav_state();
                if matches!(
                    browser::classify_for_tab(
                        &raw,
                        self.fixture.as_ref(),
                        tab.allowed_internal.as_ref()
                    ),
                    Ok(Target::Web(_))
                ) {
                    tab.url = raw;
                }
            }
            PageEvent::Loaded(raw) => {
                let tab = &mut self.tabs[index];
                tab.loading = false;
                tab.sync_nav_state();
                if tab
                    .notice
                    .as_ref()
                    .is_some_and(|notice| notice.text == STALLED)
                {
                    tab.notice = None;
                }
                if matches!(
                    browser::classify_for_tab(
                        &raw,
                        self.fixture.as_ref(),
                        tab.allowed_internal.as_ref()
                    ),
                    Ok(Target::Web(_))
                ) {
                    tab.url = raw;
                }
                self.save(cx);
            }
            PageEvent::Title(title) => {
                self.tabs[index].title = title;
                self.save(cx);
            }
            PageEvent::History {
                can_go_back,
                can_go_forward,
            } => {
                self.tabs[index].can_go_back = can_go_back;
                self.tabs[index].can_go_forward = can_go_forward;
            }
            PageEvent::Blocked { raw, reason } => self.refuse(id, &raw, reason, cx),
            PageEvent::External(url) => self.offer(id, url, cx),
            PageEvent::Shortcut(_) => {}
        }
        cx.notify();
    }

    fn refuse(&mut self, id: u64, raw: &str, reason: Blocked, cx: &mut Context<Self>) {
        self.record(raw, &reason);
        if let Some(index) = self.index_of(id) {
            // The notice offers what its text asks for: the page for a
            // download, the pop-up's own address for a pop-up. Only a web
            // address the tab's policy admits is offered.
            let offer = match reason {
                Blocked::Download => {
                    let tab = &self.tabs[index];
                    self.web_for_tab(tab, &tab.url)
                }
                Blocked::Popup => {
                    let tab = &self.tabs[index];
                    self.web_for_tab(tab, raw)
                }
                _ => None,
            };
            let tab = &mut self.tabs[index];
            // Offer explicit internal-host trust ONLY on the tab's own initial
            // direct open (never on cross-origin redirects or subframes from a
            // live page).
            let trust_host = if matches!(reason, Blocked::Internal) && tab.page.is_none() {
                let origin_host = Url::parse(&tab.origin_url)
                    .ok()
                    .and_then(|url| browser::host_key(&url));
                let candidate = browser::trustable_internal_host(raw);
                candidate.filter(|host| origin_host.as_deref() == Some(host.as_str()))
            } else {
                None
            };
            tab.loading = false;
            tab.notice = Some(Notice {
                text: reason.to_string(),
                offer,
                trust_host,
            });
        }
        cx.notify();
    }

    fn web_for_tab(&self, tab: &Tab, raw: &str) -> Option<Url> {
        match browser::classify_for_tab(raw, self.fixture.as_ref(), tab.allowed_internal.as_ref()) {
            Ok(Target::Web(url)) => Some(url),
            _ => None,
        }
    }

    fn offer(&mut self, id: u64, url: Url, cx: &mut Context<Self>) {
        if let Some(index) = self.index_of(id) {
            self.tabs[index].notice = Some(Notice {
                text: "This link opens in another app.".into(),
                offer: Some(url),
                trust_host: None,
            });
        }
        cx.notify();
    }

    fn record(&self, raw: &str, reason: &Blocked) {
        let audit = Audit::new(raw, reason);
        log::info!("browser: refused {audit:?}");
        let Some(path) = &self.audit else {
            return;
        };
        let line = serde_json::to_string(&audit).unwrap_or_default();
        let written = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{line}"));
        if let Err(err) = written {
            log::warn!("browser: audit write failed: {err}");
        }
    }

    pub(super) fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.active {
            self.tabs[index].notice = None;
        }
        self.sync(cx);
    }

    /// Hides the zoom refusal. The page keeps the zoom the toolbar shows and
    /// is given the saved zoom again the next time its tab is shown.
    pub(super) fn dismiss_zoom_error(&mut self, cx: &mut Context<Self>) {
        if let Some(tab) = self.active.and_then(|index| self.tabs.get_mut(index)) {
            tab.zoom_error = None;
        }
        cx.notify();
    }

    pub(super) fn back(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        let tab = &mut self.tabs[index];
        if !tab.can_go_back() {
            return;
        }
        if let Some(page) = &tab.page {
            page.back();
            tab.sync_nav_state();
            cx.notify();
        }
    }

    pub(super) fn forward(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        let tab = &mut self.tabs[index];
        if !tab.can_go_forward() {
            return;
        }
        if let Some(page) = &tab.page {
            page.forward();
            tab.sync_nav_state();
            cx.notify();
        }
    }

    /// Stops an in-flight load or cancels pending startup (DNS preflight or
    /// engine creation), clearing its stall timer.
    pub(super) fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        let tab = &mut self.tabs[index];
        if let Some(page) = &tab.page {
            page.stop();
        } else {
            tab.stopped = true;
        }
        tab.loading = false;
        tab.starting = false;
        tab.load += 1;
        cx.notify();
    }

    /// Reload, or retry a tab that never started.
    pub(super) fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        let tab = &mut self.tabs[index];
        // A first load still being checked or started has nothing to retry yet.
        if tab.starting {
            return;
        }
        tab.stopped = false;
        let id = tab.id;
        match tab.page.clone() {
            Some(page) => {
                tab.notice = None;
                tab.loading = true;
                self.watch_load(id, cx);
                page.reload();
            }
            None => {
                let raw = tab.url.clone();
                match browser::classify_for_tab(
                    &raw,
                    self.fixture.as_ref(),
                    tab.allowed_internal.as_ref(),
                ) {
                    Ok(Target::Web(url)) => {
                        tab.notice = None;
                        self.check(id, url, cx);
                    }
                    Err(reason) => {
                        // Preserve the explanation and any opt-in Trust button on retry.
                        self.refuse(id, &raw, reason, cx);
                    }
                    Ok(_) => {}
                }
            }
        }
        cx.notify();
    }

    pub(crate) fn find_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let handled = self.shown && self.active_tab().is_some_and(|tab| tab.page.is_some());
        if handled {
            self.open_find_bar(window, cx);
        }
        handled
    }

    pub(super) fn open_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active_tab().is_none_or(|tab| tab.page.is_none()) {
            return;
        }
        self.find_open = true;
        self.find_input
            .update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    pub(super) fn close_find_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find_open {
            return;
        }
        self.find_open = false;
        if let Some(page) = self.active_tab().and_then(|tab| tab.page.as_ref()) {
            page.find("", FindMode::Next);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    pub(super) fn find_in_page(&mut self, mode: FindMode, cx: &mut Context<Self>) {
        let query = self.find_input.read(cx).value().to_string();
        if let Some(page) = self.active_tab().and_then(|tab| tab.page.as_ref()) {
            page.find(&query, mode);
        }
    }

    /// Explicitly trusts the active tab's directly opened internal host, pins
    /// it to its approved resolved IP addresses off the UI thread, and loads it.
    pub(super) fn trust_active_host(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.active else {
            return;
        };
        let tab = &mut self.tabs[index];
        if tab.page.is_some() || tab.starting {
            return;
        }
        let Some(host) = tab
            .notice
            .as_ref()
            .and_then(|notice| notice.trust_host.clone())
            .and_then(|host| browser::normalize_trusted_host(&host))
        else {
            return;
        };
        let id = tab.id;
        let raw = tab.url.clone();
        tab.starting = true;
        tab.stopped = false;
        tab.loading = true;
        tab.notice = None;
        let load = self.watch_load(id, cx);
        let checker = self.checker.clone();
        let target = raw.clone();
        let resolved = cx
            .background_executor()
            .spawn(async move { checker.resolve_for_trust(&target) });
        cx.spawn(async move |this, cx| {
            let result = resolved.await;
            let _ = this.update(cx, |this, cx| {
                this.host_trusted(id, load, &host, &raw, result, cx)
            });
        })
        .detach();
        cx.notify();
    }

    fn host_trusted(
        &mut self,
        id: u64,
        load: u64,
        expected_host: &str,
        raw: &str,
        result: Result<TrustedHost, Blocked>,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        if self.tabs[index].load != load {
            return;
        }
        match result {
            Ok(trusted) if trusted.host == expected_host => {
                self.trusted_hosts.push(trusted.clone());
                self.trusted_hosts = browser::sanitize_trusted_hosts(&self.trusted_hosts);
                let Some(saved) = self
                    .trusted_hosts
                    .iter()
                    .find(|entry| entry.host == trusted.host)
                    .cloned()
                else {
                    self.tabs[index].starting = false;
                    self.refuse(id, raw, Blocked::Internal, cx);
                    return;
                };
                if let Ok(Target::Web(normalized)) =
                    browser::classify_for_tab(raw, self.fixture.as_ref(), Some(&saved))
                {
                    let normalized_str = normalized.to_string();
                    let tab = &mut self.tabs[index];
                    if Url::parse(&tab.origin_url).ok().as_ref() == Some(&normalized) {
                        tab.origin_url = normalized_str.clone();
                    }
                    tab.url = normalized_str;
                    tab.allowed_internal = Some(saved);
                    tab.notice = None;
                    self.save(cx);
                    self.start_page(id, load, normalized, cx);
                } else {
                    self.tabs[index].starting = false;
                    self.refuse(id, raw, Blocked::Internal, cx);
                }
            }
            Ok(_) => {
                self.tabs[index].starting = false;
                self.refuse(id, raw, Blocked::Internal, cx);
            }
            Err(reason) => {
                self.tabs[index].starting = false;
                self.refuse(id, raw, reason, cx);
            }
        }
        cx.notify();
    }

    /// Revokes explicit trust for the active tab's internal host and tears down
    /// any live tabs scoped to that host.
    pub(super) fn revoke_active_host_trust(&mut self, cx: &mut Context<Self>) {
        let Some(host) = self.active_tab().and_then(|tab| {
            tab.allowed_internal
                .as_ref()
                .map(|entry| entry.host.clone())
        }) else {
            return;
        };
        self.trusted_hosts.retain(|entry| entry.host != host);
        for tab in &mut self.tabs {
            if tab
                .allowed_internal
                .as_ref()
                .is_some_and(|entry| entry.host == host)
            {
                tab.allowed_internal = None;
                if let Some(page) = tab.page.take() {
                    page.focus_parent();
                    page.set_visible(false);
                }
                if browser::trustable_internal_host(&tab.origin_url).as_deref()
                    == Some(host.as_str())
                {
                    tab.url = tab.origin_url.clone();
                }
                tab.visible = false;
                tab.loading = false;
                tab.starting = false;
                tab.load += 1;
                tab.can_go_back = false;
                tab.can_go_forward = false;
                tab.notice = Some(Notice {
                    text: Blocked::Internal.to_string(),
                    offer: None,
                    trust_host: browser::trustable_internal_host(&tab.url),
                });
            }
        }
        self.find_open = false;
        self.save(cx);
        self.sync(cx);
    }

    /// Ctrl+Tab and Ctrl+Shift+Tab: the next or previous tab, the bookmark
    /// list included, wrapping around.
    pub(super) fn cycle(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.tabs.len() + 1;
        let position = self.active.map_or(0, |index| index + 1);
        let next = if forward {
            (position + 1) % count
        } else {
            (position + count - 1) % count
        };
        self.select(next.checked_sub(1), cx);
    }

    /// Ctrl+F4: close the selected page tab.
    pub(super) fn close_active(&mut self, cx: &mut Context<Self>) {
        if let Some(index) = self.active {
            self.close(index, cx);
        }
    }

    /// Alt+= / Alt+-: zoom only while a page tab is shown, as Electron's
    /// listener lives only in a mounted page tab; the toolbar buttons' step.
    /// True when a shown page took the key. A tab with no page (a refused
    /// address, or no engine on this system) has nothing to zoom, so its zoom
    /// isn't changed or saved. Otherwise the caller lets the keystroke
    /// through, so Option+= and Option+- still type in text fields.
    pub(crate) fn zoom_shortcut(&mut self, zoom_in: bool, cx: &mut Context<Self>) -> bool {
        let handled = self.shown && self.active_tab().is_some_and(|tab| tab.page.is_some());
        if handled {
            self.zoom_by(if zoom_in { ZOOM_DELTA } else { -ZOOM_DELTA }, cx);
        }
        handled
    }

    /// The zoom the toolbar shows: the selected page's own, so it never
    /// shows a zoom that page doesn't have, or the saved zoom while the tab
    /// has no page.
    pub(super) fn shown_zoom(&self) -> f64 {
        self.active_tab()
            .filter(|tab| tab.page.is_some())
            .map_or(self.zoom, |tab| tab.applied_zoom)
    }

    /// One step from the zoom the toolbar shows. The selected tab's page must
    /// take it first: when its engine refuses, nothing is saved and the tab
    /// says why, beside any other notice. Once it is taken (or the tab has
    /// no page), it is saved and every other page is given it.
    pub(super) fn zoom_by(&mut self, delta: f64, cx: &mut Context<Self>) {
        let zoom = browser::clamp_zoom(((self.shown_zoom() + delta) * 10.0).round() / 10.0);
        let selected = self.active.and_then(|index| self.tabs.get_mut(index));
        if let Some(tab) = selected
            && !apply_zoom(tab, zoom)
        {
            cx.notify();
            return;
        }
        self.zoom = zoom;
        for tab in &mut self.tabs {
            if tab.applied_zoom != zoom {
                apply_zoom(tab, zoom);
            }
        }
        self.save(cx);
        cx.notify();
    }

    /// The shown tab's page takes the saved zoom if it doesn't have it yet:
    /// it refused it earlier, or it is new. A refusal leaves the page's zoom
    /// on the toolbar and says why; the next time the tab is shown it is
    /// asked again.
    fn catch_up_zoom(&mut self) {
        let zoom = self.zoom;
        if let Some(tab) = self.active.and_then(|index| self.tabs.get_mut(index))
            && tab.applied_zoom != zoom
        {
            apply_zoom(tab, zoom);
        }
    }

    /// The toolbar's Open externally: always the page the tab shows.
    pub(super) fn open_externally(&mut self, cx: &mut Context<Self>) {
        let url = self
            .active_tab()
            .and_then(|tab| self.web_for_tab(tab, &tab.url));
        if let Some(url) = url {
            cx.open_url(url.as_str());
        }
    }

    /// The notice's button: the link it offers (a `mailto:` link, the page
    /// itself when this window can't show it or a download was refused, or a
    /// refused pop-up's address).
    pub(super) fn open_offer(&mut self, cx: &mut Context<Self>) {
        let url = self
            .active_tab()
            .and_then(|tab| tab.notice.as_ref())
            .and_then(|notice| notice.offer.clone());
        if let Some(url) = url {
            cx.open_url(url.as_str());
        }
    }

    /// Keeps the page over the area its tab's content occupies. Returns
    /// whether this is the first known area, so the page may now be shown.
    pub(super) fn place(&self, id: u64, bounds: Bounds<Pixels>) -> bool {
        let Some(tab) = self.index_of(id).map(|index| &self.tabs[index]) else {
            return false;
        };
        let first = tab.bounds.get().is_none();
        if tab.bounds.get() != Some(bounds) {
            tab.bounds.set(Some(bounds));
            if let Some(page) = &tab.page {
                page.set_bounds(bounds);
            }
        }
        first
    }

    fn save(&self, cx: &mut Context<Self>) {
        // Refused tabs aren't saved, so the selection is re-counted among the
        // saved ones; a selected refused tab saves as the bookmark list.
        let kept = self
            .tabs
            .iter()
            .enumerate()
            .filter(|(_, tab)| {
                matches!(
                    browser::classify_for_tab(
                        &tab.url,
                        self.fixture.as_ref(),
                        tab.allowed_internal.as_ref(),
                    ),
                    Ok(Target::Web(_))
                )
            })
            .collect::<Vec<_>>();
        let session = Session {
            active: self
                .active
                .and_then(|active| kept.iter().position(|(index, _)| *index == active)),
            tabs: kept
                .into_iter()
                .map(|(_, tab)| browser::Tab {
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    origin_url: (tab.origin_url != tab.url).then(|| tab.origin_url.clone()),
                })
                .collect(),
            zoom: self.zoom,
            trusted_hosts: self.trusted_hosts.clone(),
        };
        let Some(path) = &self.config_file else {
            return;
        };
        if Session::load(&Settings::global(cx).config, self.fixture.as_ref()) != session {
            Settings::update_at(cx, path, |config| session.store(config));
        }
    }
}

/// Gives `tab`'s page `zoom`. Its record changes only with the engine's
/// answer: a taken zoom is recorded and clears an earlier refusal; a refused
/// one is kept as the tab's zoom error. False only when the page refused; a
/// tab without a page has nothing to refuse.
fn apply_zoom(tab: &mut Tab, zoom: f64) -> bool {
    let Some(page) = &tab.page else {
        return true;
    };
    match page.zoom(zoom) {
        Ok(()) => {
            tab.applied_zoom = zoom;
            tab.zoom_error = None;
            true
        }
        Err(error) => {
            log::warn!("browser: zoom failed: {error}");
            tab.zoom_error = Some(error);
            false
        }
    }
}

impl BrowserView {
    pub(crate) fn destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        cx: &gpui_kit::App,
    ) -> crate::shell::navigation::Destination {
        self.destination_at(self.active, entity, cx)
    }
    fn destination_at(
        &self,
        index: Option<usize>,
        entity: Entity<Self>,
        cx: &App,
    ) -> crate::shell::navigation::Destination {
        let id = index.and_then(|i| self.tabs.get(i)).map(|t| t.id);
        let _ = cx;
        let closing = entity.clone();
        crate::shell::navigation::Destination {
            key: format!("browser:{id:?}"),
            label: index
                .and_then(|i| self.tabs.get(i))
                .map(|t| format!("Browser: {}", t.label()))
                .unwrap_or_else(|| "Bookmarks".into()),
            section: Some(crate::app::Section::Bookmarks),
            badge: None,
            available: std::rc::Rc::new(|_| true),
            close: std::rc::Rc::new(move |cx| {
                closing.update(cx, |view, cx| {
                    if let Some(index) = id.and_then(|id| view.tabs.iter().position(|t| t.id == id))
                    {
                        view.close(index, cx);
                    }
                });
            }),
            restore: std::rc::Rc::new(move |window, cx| {
                let _ = window;
                entity.update(cx, |view, cx| {
                    let index = id.and_then(|id| view.tabs.iter().position(|t| t.id == id));
                    view.select(index, cx);
                });
            }),
        }
    }
}

impl BrowserView {
    pub(crate) fn is_home(&self) -> bool {
        self.active.is_none()
    }

    /// Returns a sanitized public URL (origin + path, stripping credentials,
    /// query parameters, and fragments) and title for the active browser tab,
    /// for Buddy Assistant context. Returns `None` when the bookmark list is shown.
    pub(crate) fn active_tab_context(&self) -> Option<(Option<String>, String)> {
        let tab = self.active_tab()?;
        let safe_url = match browser::classify(&tab.url, self.fixture.as_ref()) {
            Ok(Target::Web(url)) => {
                let mut clean = url.origin().ascii_serialization();
                clean.push_str(url.path());
                Some(clean)
            }
            _ => None,
        };
        Some((safe_url, tab.title.trim().to_string()))
    }
}

impl BrowserView {
    pub(crate) fn destinations(
        &self,
        entity: Entity<Self>,
        cx: &App,
    ) -> Vec<crate::shell::navigation::Destination> {
        (0..self.tabs.len())
            .map(|i| self.destination_at(Some(i), entity.clone(), cx))
            .collect()
    }
}
