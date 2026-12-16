//! The platform webview behind a browser tab. A trait, so view tests run
//! without an engine and a platform without one falls back to the system
//! browser instead of failing.

use std::rc::Rc;
use std::sync::Arc;

use buddy_core::browser::{Blocked, Checker, Url};
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::{Bounds, Keystroke, Pixels};
use raw_window_handle::RawWindowHandle;

/// What a page reports back, in engine order.
#[derive(Debug, Clone, PartialEq)]
pub enum PageEvent {
    Loading(String),
    Loaded(String),
    Title(String),
    Blocked {
        raw: String,
        reason: Blocked,
    },
    External(Url),
    /// A Buddy-claimed shortcut pressed while the native webview had focus
    /// (WebView2 `AcceleratorKeyPressed` on Windows, local AppKit monitor on macOS).
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    Shortcut(Keystroke),
}

pub struct PageConfig {
    pub url: Url,
    pub bounds: Bounds<Pixels>,
    pub checker: Arc<Checker>,
    pub events: UnboundedSender<PageEvent>,
    /// Create the page already on screen. Set only when the engine asks for
    /// it (`Host::shows_at_creation`) and the tab is showing right then.
    pub visible: bool,
    /// Buddy's shortcuts. An engine whose page can receive keys meant for
    /// Buddy (WebKitGTK under X11) hands these back to the window.
    pub shortcuts: Vec<Keystroke>,
}

/// One live engine view. Every call is best effort: an engine error is
/// logged by the implementation and never panics the app.
pub trait Page {
    fn load(&self, url: &Url);
    fn back(&self);
    fn forward(&self);
    fn reload(&self);
    fn set_bounds(&self, bounds: Bounds<Pixels>);
    fn set_visible(&self, visible: bool);
    fn focus_parent(&self);
    /// The engine's refusal is returned, so the toolbar never shows a zoom
    /// the page doesn't have. A new page starts at `ENGINE_ZOOM`; the view
    /// gives it the saved zoom once it exists.
    fn zoom(&self, zoom: f64) -> Result<(), String>;
    /// The address the page shows now, including same-document changes
    /// (`history.pushState`, fragments) that fire no load event.
    fn url(&self) -> Option<String>;
}

/// Why this window can't embed pages. `Display` is the text the tab shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unavailable(pub String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

pub trait Host {
    /// Builds a page inside the window. Must not run inside a GPUI update:
    /// engines pump the message loop while they start.
    fn create(
        &self,
        parent: Option<RawWindowHandle>,
        config: PageConfig,
    ) -> Result<Rc<dyn Page>, Unavailable>;

    /// Engines that need the app to drive their event loop (GTK) get a
    /// call about every frame while any page exists.
    fn pump(&self) {}

    fn needs_pump(&self) -> bool {
        false
    }

    /// Engines whose pages misbehave when created hidden and shown later
    /// get them created visible when their tab is already showing.
    fn shows_at_creation(&self) -> bool {
        false
    }
}

pub fn no_window() -> Unavailable {
    Unavailable("This window can't host web pages.".into())
}
