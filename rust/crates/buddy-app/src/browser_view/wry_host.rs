//! Pages on the operating system's own engine through wry: WebView2 on
//! Windows, WKWebView on macOS, WebKitGTK on Linux X11. Every request the
//! engine lets an app intercept goes through `buddy_core::browser`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::rc::Rc;

use buddy_core::browser::{Blocked, Step, Url};
use futures::channel::mpsc::UnboundedSender;
use gpui_kit::{Bounds, Pixels};
use raw_window_handle::{HandleError, HasWindowHandle, RawWindowHandle, WindowHandle};
use wry::{
    NewWindowResponse, PageLoadEvent, PermissionResponse, Rect, WebContext, WebView, WebViewBuilder,
};

use super::host::{FindMode, Host, Page, PageConfig, PageEvent, Unavailable, no_window};

#[cfg(target_os = "linux")]
use super::linux as platform;

pub struct WryHost {
    profile: PathBuf,
    // One context per process: WebView2 requires every page to share one
    // environment, and WebKitGTK registers its handlers on it.
    context: RefCell<Option<WebContext>>,
    requests: Rc<Requests>,
}

impl WryHost {
    pub fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            context: RefCell::default(),
            requests: Rc::default(),
        }
    }
}

/// Which page last asked for each address, newest last. WebKitGTK reports
/// downloads on the shared context, where only the first page's handler runs,
/// so a refused download is credited to the page whose navigation requested
/// it (#875: the notice landed on another tab). Other engines report each
/// download on its own page, which is also the one that requested it.
#[derive(Default)]
struct Requests(RefCell<VecDeque<(String, UnboundedSender<PageEvent>)>>);

impl Requests {
    const KEPT: usize = 32;

    fn record(&self, raw: &str, page: &UnboundedSender<PageEvent>) {
        let mut requests = self.0.borrow_mut();
        requests.retain(|(requested, _)| requested != raw);
        requests.push_back((raw.to_owned(), page.clone()));
        if requests.len() > Self::KEPT {
            requests.pop_front();
        }
    }

    /// The live page that last requested `raw`, if any.
    fn requester(&self, raw: &str) -> Option<UnboundedSender<PageEvent>> {
        self.0
            .borrow()
            .iter()
            .rev()
            .find(|(requested, page)| requested == raw && !page.is_closed())
            .map(|(_, page)| page.clone())
    }
}

struct Parent(RawWindowHandle);

impl HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        // SAFETY: the handle comes from the live GPUI window that owns the
        // page, and is used only for the synchronous build call.
        Ok(unsafe { WindowHandle::borrow_raw(self.0) })
    }
}

fn parent(raw: RawWindowHandle) -> Result<Parent, Unavailable> {
    #[cfg(target_os = "linux")]
    return platform::parent(raw).map(Parent);
    #[cfg(windows)]
    if wry::webview_version().is_err() {
        return Err(Unavailable::new(
            "Web pages need the Microsoft Edge WebView2 Runtime, which isn't installed.",
        ));
    }
    #[cfg(not(target_os = "linux"))]
    Ok(Parent(raw))
}

fn rect(bounds: Bounds<Pixels>) -> Rect {
    Rect {
        position: wry::dpi::LogicalPosition::new(
            f32::from(bounds.origin.x) as f64,
            f32::from(bounds.origin.y) as f64,
        )
        .into(),
        size: wry::dpi::LogicalSize::new(
            f32::from(bounds.size.width).max(1.0) as f64,
            f32::from(bounds.size.height).max(1.0) as f64,
        )
        .into(),
    }
}

impl Host for WryHost {
    fn create(
        &self,
        parent_handle: Option<RawWindowHandle>,
        config: PageConfig,
    ) -> Result<Rc<dyn Page>, Unavailable> {
        let parent = parent(parent_handle.ok_or_else(no_window)?)?;
        let mut context = self.context.borrow_mut();
        let context = context.get_or_insert_with(|| WebContext::new(Some(self.profile.clone())));

        let PageConfig {
            url,
            bounds,
            checker,
            allowed_internal,
            events,
            visible,
            shortcuts,
        } = config;
        let send = |events: &futures::channel::mpsc::UnboundedSender<PageEvent>, event| {
            // A closed channel means the tab is gone; nothing to report to.
            let _ = events.unbounded_send(event);
        };

        #[cfg(windows)]
        let frames = (checker.clone(), allowed_internal.clone(), events.clone());
        #[cfg(windows)]
        let history_events = events.clone();
        #[cfg(any(windows, target_os = "macos"))]
        let shortcut_events = events.clone();
        let nav = events.clone();
        let requests = self.requests.clone();
        let requesters = self.requests.clone();
        let popups = events.clone();
        let downloads = events.clone();
        let permissions = events.clone();
        let titles = events.clone();
        let loads = events;
        let builder = WebViewBuilder::new_with_web_context(context)
            .with_url(url.as_str())
            .with_bounds(rect(bounds))
            .with_visible(visible)
            .with_focused(false)
            // Keep script-initiated clipboard reads disabled on every platform
            // (`wry` maps `true` to ungated DOM paste on WebKitGTK and an
            // allow-all CLIPBOARD_READ handler on WebView2). Standard user
            // copy/cut/paste continues to work via keyboard shortcuts and the
            // filtered right-click context menu.
            .with_clipboard(false)
            .with_devtools(false)
            .with_back_forward_navigation_gestures(false)
            .with_navigation_handler(move |raw| {
                let step = checker.navigation_for_tab(&raw, allowed_internal.as_ref());
                match step {
                    Step::Allow => {
                        requests.record(&raw, &nav);
                        true
                    }
                    Step::Block(reason) => {
                        send(&nav, PageEvent::Blocked { raw, reason });
                        false
                    }
                    Step::External(url) => {
                        send(&nav, PageEvent::External(url));
                        false
                    }
                }
            })
            .with_new_window_req_handler(move |raw, _| {
                send(
                    &popups,
                    PageEvent::Blocked {
                        raw,
                        reason: Blocked::Popup,
                    },
                );
                NewWindowResponse::Deny
            })
            .with_download_started_handler(move |raw, _| {
                let page = requesters.requester(&raw);
                send(
                    page.as_ref().unwrap_or(&downloads),
                    PageEvent::Blocked {
                        raw,
                        reason: Blocked::Download,
                    },
                );
                false
            })
            .with_permission_handler(move |kind| {
                let _ = permissions.unbounded_send(PageEvent::Blocked {
                    raw: String::new(),
                    reason: Blocked::Permission(kind.to_string()),
                });
                PermissionResponse::Deny
            })
            .with_document_title_changed_handler(move |title| {
                send(&titles, PageEvent::Title(title))
            })
            .with_on_page_load_handler(move |event, url| {
                send(
                    &loads,
                    match event {
                        PageLoadEvent::Started => PageEvent::Loading(url),
                        PageLoadEvent::Finished => PageEvent::Loaded(url),
                    },
                )
            });
        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows as _;
            builder
                .with_browser_accelerator_keys(true)
                .with_default_context_menus(true)
        };
        #[cfg(target_os = "macos")]
        let builder = {
            use wry::WebViewBuilderExtDarwin as _;
            builder
                .with_data_store_identifier(buddy_core::browser::data_store_id(&self.profile))
                .with_allow_link_preview(false)
        };
        let webview = builder.build_as_child(&parent).map_err(|err| {
            log::warn!("browser: page creation failed: {err}");
            Unavailable::new("The web engine couldn't start.")
        })?;
        #[cfg(target_os = "linux")]
        let linux_webview = platform::hand_back(parent.0, shortcuts);
        // Without the frame guard a frame could reach the network unchecked, so
        // no page is shown at all.
        #[cfg(windows)]
        guard_frames(&webview, frames.0, frames.1, frames.2).map_err(|err| {
            log::warn!("browser: frame guard failed: {err}");
            Unavailable::new("The web engine couldn't start.")
        })?;
        #[cfg(windows)]
        if let Err(err) = observe_history(&webview, history_events) {
            log::warn!("browser: history observer failed: {err}");
        }
        #[cfg(windows)]
        if let Err(err) = filter_context_menu(&webview) {
            log::warn!("browser: context menu filter failed, disabling default menu: {err}");
            disable_default_context_menus(&webview);
        }
        #[cfg(windows)]
        if let Err(err) = forward_shortcuts(&webview, shortcuts, shortcut_events) {
            log::warn!("browser: shortcut forwarding failed: {err}");
        }
        #[cfg(target_os = "macos")]
        let monitor = install_macos_shortcuts(&webview, shortcuts, shortcut_events);
        Ok(Rc::new(WryPage {
            webview,
            #[cfg(target_os = "macos")]
            _monitor: monitor,
            #[cfg(target_os = "linux")]
            linux_webview,
        }))
    }

    fn pump(&self) {
        #[cfg(target_os = "linux")]
        platform::pump();
    }

    fn needs_pump(&self) -> bool {
        cfg!(target_os = "linux")
    }

    /// A WebKitGTK page created hidden and shown later stayed black in 6 of 7
    /// qualification runs on #875 (wry warns that such pages need several
    /// show/hide calls); created visible, 3 of 3 rendered.
    fn shows_at_creation(&self) -> bool {
        cfg!(target_os = "linux")
    }
}

/// WebView2 reports frame navigations through `FrameNavigationStarting`, which
/// wry doesn't hook (its navigation handler sees the main frame only), so frames
/// get the same decision here before any request leaves.
#[cfg(windows)]
fn guard_frames(
    webview: &WebView,
    checker: std::sync::Arc<buddy_core::browser::Checker>,
    allowed_internal: Option<buddy_core::browser::TrustedHost>,
    events: futures::channel::mpsc::UnboundedSender<PageEvent>,
) -> windows::core::Result<()> {
    use webview2_com::{NavigationStartingEventHandler, take_pwstr};
    use windows::core::PWSTR;
    use wry::WebViewExtWindows as _;

    let handler = NavigationStartingEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut uri = PWSTR::null();
        // SAFETY: WebView2 writes a CoTaskMem string into `uri`, which
        // `take_pwstr` copies and frees.
        let raw = unsafe {
            args.Uri(&mut uri)?;
            take_pwstr(uri)
        };
        let step = checker.navigation_for_tab(&raw, allowed_internal.as_ref());
        if step != Step::Allow {
            // SAFETY: a plain COM call on the live event arguments.
            unsafe { args.SetCancel(true)? };
        }
        if let Step::Block(reason) = step {
            let _ = events.unbounded_send(PageEvent::Blocked { raw, reason });
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: the WebView2 object keeps the handler for as long as it lives.
    unsafe {
        webview
            .webview()
            .add_FrameNavigationStarting(&handler, &mut token)
    }
}

/// Reports native WebView2 Back/Forward availability whenever history changes.
#[cfg(windows)]
fn observe_history(
    webview: &WebView,
    events: futures::channel::mpsc::UnboundedSender<PageEvent>,
) -> windows::core::Result<()> {
    use webview2_com::HistoryChangedEventHandler;
    use windows::core::BOOL;
    use wry::WebViewExtWindows as _;

    let handler = HistoryChangedEventHandler::create(Box::new(move |sender, _| {
        let Some(sender) = sender else {
            return Ok(());
        };
        let mut can_back = BOOL::default();
        let mut can_forward = BOOL::default();
        // SAFETY: plain COM getters on the live ICoreWebView2 sender.
        unsafe {
            sender.CanGoBack(&mut can_back)?;
            sender.CanGoForward(&mut can_forward)?;
        }
        let _ = events.unbounded_send(PageEvent::History {
            can_go_back: can_back.as_bool(),
            can_go_forward: can_forward.as_bool(),
        });
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: the WebView2 object keeps the handler for as long as it lives.
    unsafe { webview.webview().add_HistoryChanged(&handler, &mut token) }
}

/// Allowlist of safe WebView2 default context-menu commands (clipboard,
/// editing, and in-tab navigation). DevTools, Save As, View Source, Print,
/// Share, and Open in New Window/Tab are stripped.
#[cfg(any(windows, test))]
pub(super) fn is_allowed_context_menu_item(name: &str) -> bool {
    matches!(
        name,
        "back"
            | "forward"
            | "reload"
            | "copy"
            | "cut"
            | "paste"
            | "pasteAndMatchStyle"
            | "selectAll"
            | "undo"
            | "redo"
            | "delete"
            | "copyLinkLocation"
            | "copyImage"
            | "copyImageLocation"
    )
}

/// Returns indices of leading, trailing, or consecutive duplicate separators
/// to remove (in descending order) after filtering menu items.
#[cfg(any(windows, test))]
pub(super) fn redundant_separator_indices(is_separator: &[bool]) -> Vec<usize> {
    let mut remove = Vec::new();
    let mut prev_was_separator = true;
    for (index, &sep) in is_separator.iter().enumerate() {
        if sep {
            if prev_was_separator {
                remove.push(index);
            }
            prev_was_separator = true;
        } else {
            prev_was_separator = false;
        }
    }
    if let Some(last) = is_separator.len().checked_sub(1)
        && is_separator[last]
        && !remove.contains(&last)
    {
        remove.push(last);
    }
    remove.sort_unstable_by(|a, b| b.cmp(a));
    remove
}

/// Filters WebView2's right-click menu down to safe clipboard and navigation items.
#[cfg(windows)]
fn filter_context_menu(webview: &WebView) -> windows::core::Result<()> {
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND, COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR, ICoreWebView2_11,
    };
    use webview2_com::{ContextMenuRequestedEventHandler, take_pwstr};
    use windows::core::{Interface as _, PWSTR};
    use wry::WebViewExtWindows as _;

    let webview11: ICoreWebView2_11 = webview.webview().cast()?;
    let handler = ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        // SAFETY: plain COM calls on live context-menu event arguments.
        unsafe {
            let items = args.MenuItems()?;
            let mut count = 0u32;
            items.Count(&mut count)?;
            for index in (0..count).rev() {
                let item = items.GetValueAtIndex(index)?;
                let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
                item.Kind(&mut kind)?;
                if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR {
                    continue;
                }
                let keep = if kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND {
                    let mut raw_name = PWSTR::null();
                    item.Name(&mut raw_name)?;
                    let name = take_pwstr(raw_name);
                    is_allowed_context_menu_item(&name)
                } else {
                    false
                };
                if !keep {
                    items.RemoveValueAtIndex(index)?;
                }
            }
            let mut remaining = 0u32;
            items.Count(&mut remaining)?;
            let mut seps = Vec::with_capacity(remaining as usize);
            for index in 0..remaining {
                let item = items.GetValueAtIndex(index)?;
                let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND::default();
                item.Kind(&mut kind)?;
                seps.push(kind == COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR);
            }
            for index in redundant_separator_indices(&seps) {
                items.RemoveValueAtIndex(index as u32)?;
            }
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: the WebView2 object keeps the handler for as long as it lives.
    unsafe { webview11.add_ContextMenuRequested(&handler, &mut token) }
}

/// Fail-closed fallback if `ICoreWebView2_11` context-menu filtering cannot attach.
#[cfg(windows)]
fn disable_default_context_menus(webview: &WebView) {
    use wry::WebViewExtWindows as _;
    // SAFETY: plain COM calls on the live WebView2 settings object.
    unsafe {
        if let Ok(settings) = webview.webview().Settings() {
            let _ = settings.SetAreDefaultContextMenusEnabled(false);
        }
    }
}

/// Forwards Buddy's claimed shortcuts (Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+F4, and
/// app-wide accelerators) from a focused WebView2 page back to Buddy.
#[cfg(windows)]
fn forward_shortcuts(
    webview: &WebView,
    shortcuts: Vec<gpui_kit::Keystroke>,
    events: futures::channel::mpsc::UnboundedSender<PageEvent>,
) -> windows::core::Result<()> {
    use webview2_com::AcceleratorKeyPressedEventHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::{
        COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN, COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP,
        COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
    };
    use wry::WebViewExtWindows as _;

    let handler = AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
        let Some(args) = args else {
            return Ok(());
        };
        let mut kind = COREWEBVIEW2_KEY_EVENT_KIND_KEY_UP;
        let mut vk = 0u32;
        // SAFETY: plain COM getters on the live event arguments.
        unsafe {
            args.KeyEventKind(&mut kind)?;
            if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
            {
                return Ok(());
            }
            args.VirtualKey(&mut vk)?;
        }
        // SAFETY: GetKeyState reads the calling thread's message-queue key state.
        let (control, alt, shift, platform) = unsafe {
            (
                GetKeyState(i32::from(VK_CONTROL)) < 0,
                GetKeyState(i32::from(VK_MENU)) < 0,
                GetKeyState(i32::from(VK_SHIFT)) < 0,
                GetKeyState(i32::from(VK_LWIN)) < 0 || GetKeyState(i32::from(VK_RWIN)) < 0,
            )
        };
        let Some(name) = super::keys::windows_key_name(vk, shift) else {
            return Ok(());
        };
        let pressed = super::keys::Pressed {
            control,
            alt,
            shift,
            platform,
            name: &name,
        };
        if let Some(stroke) = super::keys::matched_stroke(&shortcuts, &pressed) {
            // SAFETY: plain COM setter on the live event arguments.
            unsafe { args.SetHandled(true)? };
            let _ = events.unbounded_send(PageEvent::Shortcut(stroke));
        } else if super::keys::is_blocked_browser_shortcut(&pressed) {
            // SAFETY: plain COM setter on the live event arguments.
            unsafe { args.SetHandled(true)? };
        }
        Ok(())
    }));
    let mut token = 0i64;
    // SAFETY: the WebView2 controller keeps the handler for as long as it lives.
    unsafe {
        webview
            .controller()
            .add_AcceleratorKeyPressed(&handler, &mut token)
    }
}

#[cfg(target_os = "macos")]
struct MacShortcutMonitor {
    token: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
    _block: Option<
        block2::RcBlock<
            dyn Fn(std::ptr::NonNull<objc2_app_kit::NSEvent>) -> *mut objc2_app_kit::NSEvent,
        >,
    >,
}

#[cfg(target_os = "macos")]
impl Drop for MacShortcutMonitor {
    fn drop(&mut self) {
        if let Some(token) = self.token.take() {
            // SAFETY: token came from our own local monitor registration on the main thread.
            unsafe {
                objc2_app_kit::NSEvent::removeMonitor(&token);
            }
        }
        drop(self._block.take());
    }
}

/// Installs a local AppKit keyDown monitor that intercepts Buddy's claimed
/// shortcuts while this WKWebView (or any descendant view) is first responder.
#[cfg(target_os = "macos")]
fn install_macos_shortcuts(
    webview: &WebView,
    shortcuts: Vec<gpui_kit::Keystroke>,
    events: futures::channel::mpsc::UnboundedSender<PageEvent>,
) -> Option<MacShortcutMonitor> {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSEventType, NSView};
    use wry::WebViewExtMacOS as _;

    let mtm = MainThreadMarker::new()?;
    let target_window = webview.ns_window();
    let window_number = target_window.windowNumber();
    let webview_view = webview.webview().downcast::<NSView>().ok()?;
    let block = RcBlock::new(move |event: std::ptr::NonNull<NSEvent>| {
        let original = event.as_ptr();
        // SAFETY: AppKit supplies a live NSEvent for this synchronous callback.
        let incoming = unsafe { event.as_ref() };
        if incoming.r#type() != NSEventType::KeyDown || incoming.windowNumber() != window_number {
            return original;
        }
        let Some(win) = incoming.window(mtm) else {
            return original;
        };
        if !std::ptr::eq(&*win, &*target_window) {
            return original;
        }
        let Some(responder) = win.firstResponder() else {
            return original;
        };
        let Ok(responder_view) = responder.downcast::<NSView>() else {
            return original;
        };
        if !responder_view.isDescendantOf(&webview_view) {
            return original;
        }
        let flags = incoming.modifierFlags();
        let chars = incoming
            .charactersIgnoringModifiers()
            .map(|s| s.to_string());
        let Some(name) = super::keys::macos_key_name(incoming.keyCode(), chars.as_deref()) else {
            return original;
        };
        let pressed = super::keys::Pressed {
            control: flags.contains(NSEventModifierFlags::Control),
            alt: flags.contains(NSEventModifierFlags::Option),
            shift: flags.contains(NSEventModifierFlags::Shift),
            platform: flags.contains(NSEventModifierFlags::Command),
            name: &name,
        };
        if let Some(stroke) = super::keys::matched_stroke(&shortcuts, &pressed) {
            let _ = events.unbounded_send(PageEvent::Shortcut(stroke));
            return std::ptr::null_mut();
        }
        original
    });
    // SAFETY: correctly typed heap Block on the main thread; removed in Drop.
    let token = unsafe {
        NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &block)
    }?;
    Some(MacShortcutMonitor {
        token: Some(token),
        _block: Some(block),
    })
}

struct WryPage {
    webview: WebView,
    #[cfg(target_os = "macos")]
    _monitor: Option<MacShortcutMonitor>,
    #[cfg(target_os = "linux")]
    linux_webview: Option<platform::LinuxWebView>,
}

fn logged(action: &str, result: wry::Result<()>) {
    if let Err(err) = result {
        log::warn!("browser: {action} failed: {err}");
    }
}

impl Page for WryPage {
    fn load(&self, url: &Url) {
        logged("load", self.webview.load_url(url.as_str()));
    }

    fn back(&self) {
        logged("back", self.webview.go_back());
    }

    fn forward(&self) {
        logged("forward", self.webview.go_forward());
    }

    fn reload(&self) {
        logged("reload", self.webview.reload());
    }

    fn stop(&self) {
        #[cfg(windows)]
        {
            use wry::WebViewExtWindows as _;
            // SAFETY: plain COM call on the live WebView2 object.
            if let Err(err) = unsafe { self.webview.webview().Stop() } {
                log::warn!("browser: stop failed: {err}");
            }
        }
        #[cfg(target_os = "macos")]
        {
            use wry::WebViewExtMacOS as _;
            // SAFETY: `stopLoading` is a standard no-arg selector on `WKWebView`.
            unsafe {
                let _: () = objc2::msg_send![&*self.webview.webview(), stopLoading];
            }
        }
        #[cfg(target_os = "linux")]
        if let Some(webview) = &self.linux_webview {
            webview.stop_loading();
        } else {
            logged("stop", self.webview.evaluate_script("window.stop()"));
        }
    }

    fn find(&self, query: &str, mode: FindMode) {
        let script = if query.is_empty() {
            "window.getSelection && window.getSelection().removeAllRanges()".to_owned()
        } else if let Ok(encoded) = serde_json::to_string(query) {
            match mode {
                FindMode::Incremental => format!(
                    "(function(){{var s=window.getSelection&&window.getSelection();if(s&&s.rangeCount){{s.collapseToStart();}}window.find({encoded},false,false,true,false,false,false);}})()"
                ),
                FindMode::Next => {
                    format!("window.find({encoded}, false, false, true, false, false, false)")
                }
                FindMode::Previous => {
                    format!("window.find({encoded}, false, true, true, false, false, false)")
                }
            }
        } else {
            return;
        };
        logged("find", self.webview.evaluate_script(&script));
    }

    fn nav_state(&self) -> Option<(bool, bool)> {
        Some((
            self.webview.can_go_back().ok()?,
            self.webview.can_go_forward().ok()?,
        ))
    }

    fn set_bounds(&self, bounds: Bounds<Pixels>) {
        logged("resize", self.webview.set_bounds(rect(bounds)));
    }

    fn set_visible(&self, visible: bool) {
        logged("visibility", self.webview.set_visible(visible));
    }

    fn focus_parent(&self) {
        logged("focus", self.webview.focus_parent());
    }

    fn zoom(&self, zoom: f64) -> Result<(), String> {
        self.webview.zoom(zoom).map_err(|err| err.to_string())
    }

    fn url(&self) -> Option<String> {
        self.webview.url().ok()
    }
}

#[cfg(test)]
mod tests {
    use futures::channel::mpsc;

    use super::{PageEvent, Requests};

    #[test]
    fn a_download_is_credited_to_the_live_page_that_last_requested_it() {
        let requests = Requests::default();
        let (first, mut first_events) = mpsc::unbounded::<PageEvent>();
        let (second, mut second_events) = mpsc::unbounded::<PageEvent>();
        requests.record("https://example.com/file", &first);
        requests.record("https://example.com/other", &first);
        requests.record("https://example.com/file", &second);
        let found = requests.requester("https://example.com/file").unwrap();
        found.unbounded_send(PageEvent::Title("x".into())).unwrap();
        assert!(second_events.try_recv().is_ok());
        assert!(first_events.try_recv().is_err());
        assert!(requests.requester("https://example.com/missing").is_none());
        // A closed tab's page is never credited.
        drop(second_events);
        assert!(requests.requester("https://example.com/file").is_none());
    }

    #[test]
    fn only_the_newest_requests_are_kept() {
        let requests = Requests::default();
        let (page, _events) = mpsc::unbounded::<PageEvent>();
        for index in 0..=Requests::KEPT {
            requests.record(&format!("https://example.com/{index}"), &page);
        }
        assert!(requests.requester("https://example.com/0").is_none());
        assert!(
            requests
                .requester(&format!("https://example.com/{}", Requests::KEPT))
                .is_some()
        );
    }

    #[test]
    fn context_menu_allowlist_and_separator_pruning_strip_unsafe_items() {
        for safe in [
            "back",
            "forward",
            "reload",
            "copy",
            "cut",
            "paste",
            "selectAll",
        ] {
            assert!(super::is_allowed_context_menu_item(safe), "{safe}");
        }
        for unsafe_item in [
            "inspectElement",
            "saveAs",
            "saveImageAs",
            "openLinkInNewWindow",
            "openLinkInNewTab",
            "viewSource",
            "print",
            "share",
            "webCapture",
        ] {
            assert!(
                !super::is_allowed_context_menu_item(unsafe_item),
                "{unsafe_item}"
            );
        }
        // Leading, duplicate, and trailing separators are removed cleanly.
        assert_eq!(
            super::redundant_separator_indices(&[true, false, true, true, false, true]),
            vec![5, 3, 0]
        );
        assert_eq!(
            super::redundant_separator_indices(&[false, true, false]),
            Vec::<usize>::new()
        );
        assert_eq!(
            super::redundant_separator_indices(&[true, true]),
            vec![1, 0]
        );
    }
}
