// A desktop app: release builds on Windows must not open a console window
// next to the GPUI window. Debug builds keep it so `RUST_LOG` output shows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod assets;
mod assistant_context;
mod automation_view;
mod bookmarks_view;
mod browser_view;
mod command_line;
mod copilot_view;
mod crew_view;
mod dashboard;
mod data_cache;
mod explorer_view;
mod github_prefetch;
mod github_view;
mod insights_view;
mod key_binding;
mod logging;
#[cfg(target_os = "macos")]
mod macos_menu;
#[cfg(target_os = "macos")]
mod macos_receiver;
mod notification_audio;
mod performance_probe;
mod platform_placement;
mod ralph_view;
mod runtime;
mod session_stats;
mod settings;
mod settings_view;
mod shell;
mod tempo_view;
mod terminal_view;
mod theme;
mod todoist_view;
mod view_activity;
mod window_geometry;
mod window_persistence;
#[cfg(any(windows, test))]
mod windows_coordinates;
mod zoom;

use buddy_core::config::{AppConfig, DisplayRect, WindowState};
use gpui_kit::component::TitleBar;
use gpui_kit::{
    App, AppContext as _, Bounds, DisplayId, KeyBinding, Pixels, TitlebarOptions, WindowBounds,
    WindowDecorations, WindowOptions, point, px, size,
};

use crate::app::{About, BuddyApp, Quit, Reload, ToggleFullScreen};
use crate::assets::BuddyAssets;
use crate::runtime::Runtime;
use crate::settings::Settings;
use crate::window_geometry::{DisplayArea, resolve_window_bounds};

/// Reuse the geometry saved in `window-state.json` (by this app or Electron)
/// when it still lands on a connected display; otherwise center a
/// default-sized window. The flag asks for full screen once the window is
/// shown: a window that was maximized underneath full screen opens
/// maximized first, so leaving full screen returns to maximized.
struct InitialPlacement {
    bounds: WindowBounds,
    enter_full_screen: bool,
    display_id: Option<DisplayId>,
    restore_outer: Option<Bounds<Pixels>>,
    restore_physical: Option<DisplayRect>,
}

/// Match stable IDs instead of rectangles: macOS screens can have identical
/// local bounds. A disconnected display deliberately falls back to primary.
fn saved_display_index(saved: Option<&str>, connected: &[Option<String>]) -> Option<usize> {
    let saved = saved?;
    connected
        .iter()
        .position(|uuid| uuid.as_deref() == Some(saved))
}

struct SavedDisplay {
    id: DisplayId,
    uuid: Option<String>,
    area: DisplayArea,
}

fn resolve_saved_placement(
    state: &WindowState,
    displays: &[SavedDisplay],
    primary: Option<usize>,
    screen_local: bool,
) -> Option<(Bounds<Pixels>, Option<DisplayId>)> {
    // Wayland exposes connected outputs but has no designated primary.
    let primary = primary.or_else(|| (!displays.is_empty()).then_some(0));
    let uuids: Vec<_> = displays
        .iter()
        .map(|display| display.uuid.clone())
        .collect();
    let uuid = saved_display_index(state.native_display_uuid.as_deref(), &uuids);
    let matching = |index: usize| {
        let bounds = displays[index].area.bounds;
        let Some(saved) = state.display_bounds else {
            return false;
        };
        saved.x == f64::from(f32::from(bounds.origin.x))
            && saved.y == f64::from(f32::from(bounds.origin.y))
            && saved.width == f64::from(f32::from(bounds.size.width))
            && saved.height == f64::from(f32::from(bounds.size.height))
    };
    let canonical = displays
        .iter()
        .enumerate()
        .find_map(|(index, _)| matching(index).then_some(index));
    let selected = if screen_local {
        // Electron updates global display bounds but retains unknown fields.
        // A UUID whose bounds no longer match must not override its new display.
        uuid.filter(|&index| matching(index))
            .or(canonical)
            .or(uuid)
            .or(primary)
    } else {
        None
    };
    let selected_area = selected.map(|index| displays[index].area);
    let all: Vec<_> = displays.iter().map(|display| display.area).collect();
    let candidates = if screen_local {
        selected_area.as_slice()
    } else {
        &all
    };
    let mut saved = Bounds {
        origin: point(px(state.x as f32), px(state.y as f32)),
        size: size(px(state.width as f32), px(state.height as f32)),
    };
    if screen_local
        && canonical.is_none()
        && let Some(index) = uuid
    {
        // Current records are global; retain their offset when a monitor moves.
        // Only records without display metadata use the legacy local format.
        let old_origin = state.display_bounds.map_or(point(px(0.0), px(0.0)), |old| {
            point(px(old.x as f32), px(old.y as f32))
        });
        saved.origin += displays[index].area.bounds.origin - old_origin;
    }
    let primary_area = primary.map(|index| displays[index].area);
    let mut bounds = resolve_window_bounds(saved, candidates, primary_area.as_ref())?;
    if screen_local {
        let contains = |index: usize| {
            let area = displays[index].area.bounds;
            bounds.origin.x >= area.origin.x
                && bounds.origin.y >= area.origin.y
                && bounds.origin.x + bounds.size.width <= area.origin.x + area.size.width
                && bounds.origin.y + bounds.size.height <= area.origin.y + area.size.height
        };
        let actual = selected.filter(|&index| contains(index)).or_else(|| {
            displays
                .iter()
                .enumerate()
                .find_map(|(index, _)| contains(index).then_some(index))
        });
        let index = actual?;
        bounds.origin -= displays[index].area.bounds.origin;
        return Some((bounds, Some(displays[index].id)));
    }
    Some((bounds, None))
}

fn native_window_options(placement: &InitialPlacement) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(placement.bounds),
        display_id: placement.display_id,
        window_min_size: Some(size(px(800.0), px(600.0))),
        window_decorations: Some(WindowDecorations::Client),
        app_id: Some(env!("BUDDY_APP_ID").into()),
        titlebar: Some(TitlebarOptions {
            title: Some("Buddy".into()),
            ..TitleBar::title_bar_options()
        }),
        ..TitleBar::window_options()
    }
}

fn initial_window_bounds(cx: &App) -> InitialPlacement {
    let area = |display: &std::rc::Rc<dyn gpui_kit::PlatformDisplay>| {
        platform_placement::display_area(display.as_ref(), cx)
    };
    let connected = cx.displays();
    let displays: Vec<SavedDisplay> = connected
        .iter()
        .map(|display| SavedDisplay {
            id: display.id(),
            uuid: display.uuid().ok().map(|id| id.to_string()),
            area: area(display),
        })
        .collect();
    let primary_display = cx.primary_display().or_else(|| connected.first().cloned());
    let primary = primary_display.as_ref().map(area);
    // Electron's `width: 1400, height: 900`.
    let default_size = size(px(1400.0), px(900.0));
    // First launch (or an unusable saved state): the default size fitted to
    // and centred on the primary work area, so a 1366×768 screen gets a
    // window that fits rather than one hanging past the taskbar.
    let fallback = || {
        let default = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: default_size,
        };
        let placed = resolve_window_bounds(default, &[], primary.as_ref())
            .unwrap_or_else(|| Bounds::centered(None, default_size, cx));
        InitialPlacement {
            bounds: WindowBounds::Windowed(placed),
            enter_full_screen: false,
            display_id: primary_display.as_ref().map(|display| display.id()),
            restore_outer: None,
            restore_physical: None,
        }
    };
    let Some(state) = WindowState::load() else {
        return fallback();
    };
    // Displays may have moved or shrunk since the state was written: fit the
    // window to the matching display's work area (`resolveWindowBounds`).
    // macOS rectangles are screen-local, and all screens have origin zero.
    // A disconnected saved UUID must resolve against the primary display,
    // rather than arbitrarily matching another screen with the same size.
    let primary_index = primary_display.as_ref().and_then(|primary| {
        displays
            .iter()
            .position(|display| display.id == primary.id())
    });
    let Some((bounds, selected_id)) =
        resolve_saved_placement(&state, &displays, primary_index, cfg!(target_os = "macos"))
    else {
        return fallback();
    };
    let (window_bounds, enter_full_screen) = match (state.is_maximized, state.is_full_screen) {
        (true, full_screen) => (WindowBounds::Maximized(bounds), full_screen),
        (false, true) if cfg!(windows) => (WindowBounds::Windowed(bounds), true),
        (false, true) => (WindowBounds::Fullscreen(bounds), false),
        (false, false) => (WindowBounds::Windowed(bounds), false),
    };
    let display_id = platform_placement::display_for_bounds(bounds, cx).or(selected_id);
    let gpui_bounds = platform_placement::bounds_for_gpui(bounds, cx);
    let window_bounds = match window_bounds {
        WindowBounds::Windowed(_) => WindowBounds::Windowed(gpui_bounds),
        WindowBounds::Maximized(_) => WindowBounds::Maximized(gpui_bounds),
        WindowBounds::Fullscreen(_) => WindowBounds::Fullscreen(gpui_bounds),
    };
    let restore_native_bounds = cfg!(windows)
        || (cfg!(target_os = "linux") && matches!(window_bounds, WindowBounds::Windowed(_)));
    InitialPlacement {
        bounds: window_bounds,
        enter_full_screen,
        display_id,
        restore_outer: restore_native_bounds.then_some(bounds),
        restore_physical: platform_placement::physical_bounds_for_state(&state, bounds, cx),
    }
}

#[cfg(target_os = "macos")]
fn receiver_stderr_sink(mut value: serde_json::Value) {
    use std::io::Write;
    let Some(object) = value.as_object_mut() else {
        return;
    };
    object.entry("sequence").or_insert(serde_json::json!(0));
    object.entry("millis").or_insert_with(|| {
        serde_json::json!(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
        )
    });
    let _ = writeln!(std::io::stderr().lock(), "buddy-appkit-receive {value}");
}

#[cfg(target_os = "macos")]
#[derive(Default)]
struct FixtureReceivers(std::collections::HashMap<gpui_kit::WindowId, macos_receiver::Monitor>);
#[cfg(target_os = "macos")]
impl gpui_kit::Global for FixtureReceivers {}

#[cfg(target_os = "macos")]
fn install_fixture_receiver(window: &mut gpui_kit::Window, cx: &mut App) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::rc::Rc;
    // Ordinary runs construct no Block, monitor, owner or lifecycle observer.
    if !settings::sound_diagnostic::enabled() {
        return;
    }
    let id = gpui_kit::Window::window_handle(window).window_id();
    if cx.has_global::<FixtureReceivers>() && cx.global::<FixtureReceivers>().0.contains_key(&id) {
        return;
    }
    let native = (|| {
        let raw = <gpui_kit::Window as HasWindowHandle>::window_handle(window)
            .ok()?
            .as_raw();
        let RawWindowHandle::AppKit(raw) = raw else {
            return None;
        };
        // SAFETY: GPUI owns this live main-thread NSView; window() retains its
        // own NSWindow. Nothing is resolved outside our raw owned handle.
        let view = unsafe { raw.ns_view.cast::<objc2_app_kit::NSView>().as_ref() };
        view.window()
    })();
    let Some(native) = native else {
        receiver_stderr_sink(serde_json::json!({"phase":"unavailable", "ownedWindow":false}));
        return;
    };
    if !cx.has_global::<FixtureReceivers>() {
        cx.set_global(FixtureReceivers::default());
        cx.on_window_closed(|cx, id| {
            cx.global_mut::<FixtureReceivers>().0.remove(&id);
        })
        .detach();
        cx.on_app_quit(|cx| {
            cx.global_mut::<FixtureReceivers>().0.clear();
            async {}
        })
        .detach();
    }
    if let Some(monitor) = macos_receiver::Monitor::register(
        true,
        native,
        Rc::new(receiver_stderr_sink),
        objc2::MainThreadMarker::new().expect("GPUI main thread"),
    ) {
        cx.global_mut::<FixtureReceivers>().0.insert(id, monitor);
    }
}

#[derive(Default)]
struct WindowOpening {
    in_flight: bool,
    show_about: bool,
    quitting: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum OpenCompletion {
    Ready { show_about: bool },
    SuppressedDuringQuit,
}

#[derive(Debug, PartialEq, Eq)]
enum OpenFailure {
    Fatal,
    IgnoredDuringQuit,
}

impl WindowOpening {
    fn begin_open(&mut self) -> bool {
        if self.in_flight || self.quitting {
            return false;
        }
        self.in_flight = true;
        true
    }

    fn defer_about(&mut self, has_windows: bool) -> bool {
        if !has_windows && self.in_flight && !self.quitting {
            self.show_about = true;
            return true;
        }
        false
    }

    fn begin_quit(&mut self) {
        self.quitting = true;
        self.show_about = false;
    }

    fn abort_if_quitting(&mut self) -> bool {
        if !self.quitting {
            return false;
        }
        self.in_flight = false;
        self.show_about = false;
        true
    }

    fn complete_open(&mut self) -> OpenCompletion {
        self.in_flight = false;
        let show_about = std::mem::take(&mut self.show_about);
        if self.quitting {
            OpenCompletion::SuppressedDuringQuit
        } else {
            OpenCompletion::Ready { show_about }
        }
    }

    fn fail_open(&mut self) -> OpenFailure {
        self.in_flight = false;
        self.show_about = false;
        if self.quitting {
            OpenFailure::IgnoredDuringQuit
        } else {
            OpenFailure::Fatal
        }
    }
}

impl gpui_kit::Global for WindowOpening {}

fn open_primary_window(cx: &mut App) {
    let mut startup =
        buddy_core::telemetry::OperationSpan::start(buddy_core::telemetry::Operation::Startup);
    let placement = initial_window_bounds(cx);
    let options = native_window_options(&placement);
    let open = gpui_kit::open_window(options, cx, move |window, cx| {
        if let Some(bounds) = placement.restore_outer {
            platform_placement::apply_restore_bounds(
                window,
                bounds,
                cx,
                placement.restore_physical,
            );
        }
        // Other platforms quit while the owned window still exists. macOS
        // keeps its application menu alive after the last window closes.
        #[cfg(not(target_os = "macos"))]
        window.on_window_should_close(cx, |_, cx| {
            cx.quit();
            false
        });
        if placement.enter_full_screen {
            window.on_next_frame(|window, _| window.toggle_fullscreen());
        }
        let app = cx.new(|cx| BuddyApp::new(window, cx));
        performance_probe::install(&app, window, cx);
        app
    });
    cx.spawn(async move |cx| {
        let (_handle, _) = match open.await {
            Ok(opened) => opened,
            Err(err) => {
                cx.update(|cx| {
                    if cx.default_global::<WindowOpening>().fail_open() == OpenFailure::Fatal {
                        panic!("failed to open the Buddy window: {err:?}");
                    }
                });
                return;
            }
        };
        cx.update(|cx| {
            let show_about = match cx.default_global::<WindowOpening>().complete_open() {
                OpenCompletion::Ready { show_about } => show_about,
                OpenCompletion::SuppressedDuringQuit => return,
            };
            #[cfg(target_os = "macos")]
            {
                if settings::sound_diagnostic::enabled()
                    && _handle
                        .update(cx, |_, window, cx| install_fixture_receiver(window, cx))
                        .is_err()
                {
                    receiver_stderr_sink(
                        serde_json::json!({"phase":"unavailable", "ownedWindow":false}),
                    );
                }
                macos_menu::refresh(cx);
            }
            buddy_core::telemetry::record_window_open();
            startup.success();
            cx.activate(true);
            if show_about {
                shell::about::show(cx);
            }
        });
    })
    .detach();
}

fn open_when_displays_ready(cx: &mut App) {
    if !cx.default_global::<WindowOpening>().begin_open() {
        return;
    }
    if !cx.displays().is_empty() {
        open_primary_window(cx);
        return;
    }
    // Wayland output properties arrive after the initial registry callback.
    // Let the event loop receive them before fitting saved geometry. A host
    // with no outputs still takes the existing fallback after two seconds.
    cx.spawn(async |cx| {
        for _ in 0..100 {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(20))
                .await;
            let stop = cx.update(|cx| {
                cx.default_global::<WindowOpening>().quitting || !cx.displays().is_empty()
            });
            if stop {
                break;
            }
        }
        cx.update(|cx| {
            if cx.default_global::<WindowOpening>().abort_if_quitting() {
                return;
            }
            open_primary_window(cx);
        });
    })
    .detach();
}

fn main() {
    // GPUI's DirectComposition layer is drawn above child windows, so an
    // embedded WebView2 page would load but stay hidden under it (#822).
    #[cfg(windows)]
    if std::env::var_os("GPUI_DISABLE_DIRECT_COMPOSITION").is_none() {
        // SAFETY: the first statement of `main`, before any thread starts.
        unsafe { std::env::set_var("GPUI_DISABLE_DIRECT_COMPOSITION", "1") };
    }
    buddy_core::http::initialize_tls();
    match command_line::parse(std::env::args_os().skip(1)) {
        Ok(command_line::Command::Open) => {}
        #[cfg(windows)]
        Ok(command_line::Command::ImportElectronTempo) => {
            std::process::exit(buddy_core::tempo::credentials::electron_import::run());
        }
        Ok(command_line::Command::ImportElectronTodoist) => {
            std::process::exit(buddy_core::todoist::credentials::electron_import::run());
        }
        Ok(command_line::Command::TerminalHost) => {
            std::process::exit(buddy_core::terminal::run_terminal_host());
        }
        Ok(command_line::Command::AutomationHost) => {
            std::process::exit(buddy_core::automation::run_automation_host());
        }
        Ok(command_line::Command::RalphHost(run)) => {
            std::process::exit(buddy_core::ralph::run_ralph_host(&run));
        }
        Ok(command_line::Command::RalphExec) => {
            std::process::exit(buddy_core::ralph::run_ralph_exec());
        }
        Ok(command_line::Command::RalphGitCredential(action)) => {
            std::process::exit(buddy_core::ralph::run_ralph_git_credential(&action));
        }
        Ok(command_line::Command::PrepareCopilotRuntime(root)) => {
            std::process::exit(buddy_core::copilot_runtime::helper_main(&root));
        }
        Ok(command_line::Command::QualifyCopilot(root)) => {
            std::process::exit(buddy_core::copilot_assistant::qualification::main(root));
        }
        Ok(command_line::Command::Help) => {
            command_line::print_help();
            return;
        }
        Ok(command_line::Command::Version) => {
            println!("{} {}", env!("BUDDY_PRODUCT_NAME"), env!("BUDDY_VERSION"));
            return;
        }
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(2);
        }
    }
    logging::init();
    let mut telemetry = Some(buddy_core::telemetry::Telemetry::init(env!(
        "BUDDY_VERSION"
    )));

    let config = match AppConfig::load() {
        Ok(config) => config,
        Err(err) => {
            log::warn!("using default configuration: {err}");
            AppConfig::default()
        }
    };

    let application = gpui_kit::application().with_assets(BuddyAssets);
    #[cfg(target_os = "macos")]
    application.on_reopen(macos_menu::show_window);
    application.run(move |cx| {
        // Bind taskbar grouping, pinned shortcuts, and Windows notifications to
        // the shared drop-in AppUserModelID (`com.hemsoft.buddy`).
        #[cfg(target_os = "windows")]
        cx.set_app_identity(env!("BUDDY_APP_ID"), env!("BUDDY_PRODUCT_NAME"));
        // Flush before GPUI's 200 ms async quit budget and OS session exit.
        cx.on_app_quit(move |cx| {
            cx.default_global::<WindowOpening>().begin_quit();
            if let Some(telemetry) = telemetry.take() {
                telemetry.shutdown();
            }
            std::future::ready(())
        })
        .detach();
        gpui_kit::init(cx);
        theme::install(&config, cx);
        cx.set_global(Settings::new(config.clone()));
        cx.set_global(Runtime::start());
        data_cache::init(cx);
        view_activity::install(cx);
        session_stats::install(cx);
        zoom::init(cx);
        terminal_view::init(cx);
        bookmarks_view::init(cx);
        browser_view::init(cx);
        app::init_navigation(cx);
        explorer_view::init(cx);

        #[cfg(target_os = "macos")]
        macos_menu::bind_keys(cx);

        cx.bind_keys([
            crate::key_binding::binding("secondary-q", Quit, None, cx),
            crate::key_binding::binding(
                "secondary-r",
                Reload,
                Some("!BuddyTerminal && !BuddyTerminalPaste"),
                cx,
            ),
            crate::key_binding::binding("secondary-shift-a", app::ToggleAssistant, None, cx),
            KeyBinding::new("f11", ToggleFullScreen, None),
        ]);
        cx.on_action(|_: &Quit, cx| cx.quit());
        #[cfg(not(target_os = "macos"))]
        cx.on_action(|_: &ToggleFullScreen, cx| {
            let window = cx.active_window();
            if let Some(window) = window {
                window
                    .update(cx, |_, window, _| window.toggle_fullscreen())
                    .ok();
            }
        });
        cx.on_action(|_: &Reload, cx| match AppConfig::load() {
            Ok(config) => {
                theme::install(&config, cx);
                Settings::replace(cx, config);
                cx.refresh_windows();
            }
            Err(err) => log::warn!("reload failed: {err}"),
        });
        cx.on_action(|_: &About, cx| {
            #[cfg(target_os = "macos")]
            macos_menu::show_window(cx);
            let has_windows = !cx.windows().is_empty();
            if !cx
                .default_global::<WindowOpening>()
                .defer_about(has_windows)
            {
                shell::about::show(cx);
            }
        });
        #[cfg(not(target_os = "macos"))]
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();

        #[cfg(target_os = "macos")]
        macos_menu::install(cx);
        #[cfg(target_os = "macos")]
        cx.on_window_closed(|cx, _| macos_menu::refresh(cx))
            .detach();

        open_when_displays_ready(cx);
    });
}

#[cfg(test)]
mod placement_tests {
    use super::*;

    #[test]
    fn a_compositor_without_a_primary_output_retains_saved_size_on_recovery() {
        let state = WindowState {
            x: 50000.0,
            y: 50000.0,
            width: 900.0,
            height: 650.0,
            ..WindowState::default()
        };
        let (bounds, _) = resolve_saved_placement(&state, &[display(1, "output")], None, false)
            .expect("a connected output can recover saved geometry without a primary");
        assert_eq!(bounds.size, size(px(900.0), px(650.0)));
        assert_eq!(bounds.origin, point(px(510.0), px(215.0)));
    }

    fn display(id: u64, uuid: &str) -> SavedDisplay {
        let bounds = Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(1920.0), px(1080.0)),
        };
        SavedDisplay {
            id: DisplayId::new(id),
            uuid: Some(uuid.into()),
            area: DisplayArea {
                bounds,
                work_area: Bounds {
                    origin: point(px(0.0), px(25.0)),
                    size: size(px(1920.0), px(1030.0)),
                },
            },
        }
    }

    fn startup_options(state: &WindowState, displays: &[SavedDisplay]) -> WindowOptions {
        let (bounds, id) = resolve_saved_placement(state, displays, Some(0), true).unwrap();
        native_window_options(&InitialPlacement {
            bounds: WindowBounds::Windowed(bounds),
            enter_full_screen: false,
            display_id: id,
            restore_outer: None,
            restore_physical: None,
        })
    }

    #[test]
    fn macos_startup_options_restore_secondary_display_with_identical_local_bounds() {
        let state = WindowState {
            x: 120.0,
            y: 90.0,
            width: 1000.0,
            height: 700.0,
            native_display_uuid: Some("secondary".into()),
            ..WindowState::default()
        };
        let options = startup_options(&state, &[display(1, "primary"), display(2, "secondary")]);
        assert_eq!(options.display_id, Some(DisplayId::new(2)));
        let actual = options.window_bounds.unwrap().get_bounds();
        assert_eq!(actual.origin, point(px(120.0), px(90.0)));
        assert_eq!(actual.size, size(px(1000.0), px(700.0)));
    }

    #[test]
    fn electron_macos_global_bounds_select_display_and_ignore_stale_uuid() {
        let mut secondary = display(2, "secondary");
        secondary.area.bounds.origin = point(px(1920.0), px(-240.0));
        secondary.area.work_area.origin = secondary.area.bounds.origin;
        let displays = [display(1, "primary"), secondary];
        for uuid in [None, Some("primary"), Some("secondary")] {
            let state = WindowState {
                x: 2040.0,
                y: -150.0,
                width: 1000.0,
                height: 700.0,
                display_bounds: Some(DisplayRect {
                    x: 1920.0,
                    y: -240.0,
                    width: 1920.0,
                    height: 1080.0,
                }),
                native_display_uuid: uuid.map(str::to_string),
                ..WindowState::default()
            };
            let options = startup_options(&state, &displays);
            assert_eq!(options.display_id, Some(DisplayId::new(2)));
            assert_eq!(
                options.window_bounds.unwrap().get_bounds().origin,
                point(px(120.0), px(90.0))
            );
        }
    }

    #[test]
    fn disconnected_saved_uuid_and_offscreen_position_resolve_to_primary_options() {
        let state = WindowState {
            x: 20000.0,
            y: 90.0,
            width: 1000.0,
            height: 700.0,
            native_display_uuid: Some("disconnected".into()),
            ..WindowState::default()
        };
        let options = startup_options(&state, &[display(1, "primary")]);
        assert_eq!(options.display_id, Some(DisplayId::new(1)));
        assert_eq!(
            options.window_bounds.unwrap().get_bounds().origin,
            point(px(460.0), px(190.0))
        );
    }

    #[test]
    fn macos_global_record_retains_offset_when_secondary_moves_to_the_left() {
        let mut secondary = display(2, "secondary");
        secondary.area.bounds.origin = point(px(-1920.0), px(-240.0));
        secondary.area.work_area.origin = secondary.area.bounds.origin;
        let state = WindowState {
            x: 2040.0,
            y: -150.0,
            width: 1000.0,
            height: 700.0,
            display_bounds: Some(buddy_core::config::DisplayRect {
                x: 1920.0,
                y: -240.0,
                width: 1920.0,
                height: 1080.0,
            }),
            native_display_uuid: Some("secondary".into()),
            ..WindowState::default()
        };
        let options = startup_options(&state, &[display(1, "primary"), secondary]);
        assert_eq!(options.display_id, Some(DisplayId::new(2)));
        assert_eq!(
            options.window_bounds.unwrap().get_bounds().origin,
            point(px(120.0), px(90.0))
        );
    }

    #[test]
    fn secondary_display_is_matched_by_uuid_not_enumeration_order() {
        let displays = vec![Some("primary".into()), Some("secondary".into())];
        assert_eq!(saved_display_index(Some("secondary"), &displays), Some(1));
        let reordered = vec![Some("secondary".into()), Some("primary".into())];
        assert_eq!(saved_display_index(Some("secondary"), &reordered), Some(0));
    }

    #[test]
    fn disconnected_or_legacy_display_uses_the_geometry_fallback() {
        let displays = vec![Some("primary".into()), None];
        assert_eq!(saved_display_index(Some("disconnected"), &displays), None);
        assert_eq!(saved_display_index(None, &displays), None);
        assert_eq!(saved_display_index(Some("secondary"), &[]), None);
    }
}

#[cfg(test)]
mod window_opening_tests {
    use super::*;

    #[test]
    fn duplicate_open_requests_coalesce_and_consume_deferred_about_once() {
        let mut state = WindowOpening::default();
        assert!(state.begin_open());
        assert!(!state.begin_open());
        assert!(state.defer_about(false));
        assert!(!state.defer_about(true));
        assert_eq!(
            state.complete_open(),
            OpenCompletion::Ready { show_about: true }
        );
        // Subsequent open starts cleanly and does not replay the consumed About.
        assert!(state.begin_open());
        assert_eq!(
            state.complete_open(),
            OpenCompletion::Ready { show_about: false }
        );
    }

    #[test]
    fn failed_open_clears_pending_state_and_is_fatal_outside_shutdown() {
        let mut state = WindowOpening::default();
        assert!(state.begin_open());
        assert!(state.defer_about(false));
        assert_eq!(state.fail_open(), OpenFailure::Fatal);
        assert!(!state.in_flight);
        assert!(!state.show_about);
        // After a non-fatal recovery or retry, a new open can proceed.
        assert!(state.begin_open());
    }

    #[test]
    fn quitting_blocks_new_opens_and_suppresses_late_completion_and_failure() {
        let mut state = WindowOpening::default();
        assert!(state.begin_open());
        assert!(state.defer_about(false));
        state.begin_quit();
        assert!(!state.begin_open());
        assert!(!state.defer_about(false));
        assert_eq!(state.complete_open(), OpenCompletion::SuppressedDuringQuit);
        assert!(!state.in_flight);
        assert!(!state.show_about);

        let mut failing = WindowOpening::default();
        assert!(failing.begin_open());
        failing.begin_quit();
        assert_eq!(failing.fail_open(), OpenFailure::IgnoredDuringQuit);
        assert!(!failing.in_flight);

        let mut waiting = WindowOpening::default();
        assert!(waiting.begin_open());
        assert!(waiting.defer_about(false));
        waiting.begin_quit();
        assert!(waiting.abort_if_quitting());
        assert!(!waiting.in_flight);
        assert!(!waiting.show_about);
    }
}
