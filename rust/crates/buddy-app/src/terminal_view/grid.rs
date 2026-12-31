mod ime;
mod paint;

use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use buddy_core::terminal::{
    InputError, InputStatus, InputTicket, Key, Modifiers, ScreenSnapshot, Session, SessionStatus,
    TerminalSize,
};
use gpui_kit::base::input::{Copy as MenuCopy, Paste as MenuPaste, SelectAll as MenuSelectAll};
use gpui_kit::component::button::Button;
use gpui_kit::component::{ActiveTheme, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    ClipboardItem, Context, EventEmitter, FocusHandle, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement, Pixels, Point,
    Render, Role, ScrollDelta, ScrollEvent, StatefulInteractiveElement, Styled, Window, div, px,
};

use crate::zoom::zpx;

pub enum GridEvent {
    StatusChanged,
    FocusControls,
    WorkingDirectory(String),
    Selected,
    PasteWritten { tag: Option<String> },
    PasteUncertain { tag: Option<String> },
    PasteNotSent { tag: Option<String> },
}

gpui_kit::actions!(terminal, [ShellTab, ShellBackTab, FocusControls]);

pub(super) fn init(cx: &mut gpui_kit::App) {
    cx.bind_keys([
        gpui_kit::KeyBinding::new("tab", ShellTab, Some("BuddyTerminal")),
        gpui_kit::KeyBinding::new("shift-tab", ShellBackTab, Some("BuddyTerminal")),
        gpui_kit::KeyBinding::new("ctrl-shift-p", FocusControls, Some("BuddyTerminal")),
    ]);
}

fn native_text(text: Option<&str>, control: bool, alt: bool, macos: bool) -> bool {
    text.is_some_and(|text| (!control || alt) && (!alt || macos || control || !text.is_ascii()))
}

const BELL_FLASH_DURATION: Duration = Duration::from_millis(250);

/// Returns the local scrollback line delta for `Shift+PageUp` / `Shift+PageDown`,
/// or `None` when the keystroke should continue to PTY key encoding.
fn history_page_scroll_delta(
    key: &str,
    shift: bool,
    control: bool,
    alt: bool,
    platform: bool,
    rows: u16,
) -> Option<i32> {
    if !shift || control || alt || platform {
        return None;
    }
    let page = i32::from(rows).saturating_sub(1).max(1);
    match key {
        "pageup" => Some(page),
        "pagedown" => Some(-page),
        _ => None,
    }
}

/// Maps a pointer Y coordinate within a track `[track_top, track_top + track_height]`
/// to a terminal `scroll_offset` (`history_size` at the top, `0` at the bottom),
/// accounting for the thumb height and an optional pointer grab offset inside the thumb.
fn scrollbar_offset_for_pointer(
    pointer_y: f32,
    track_top: f32,
    track_height: f32,
    rows: usize,
    history_size: usize,
    grab_offset: Option<f32>,
) -> Option<usize> {
    let (_, thumb_height) = paint::scrollbar_thumb_geometry(track_height, rows, history_size, 0)?;
    let travel = (track_height - thumb_height).max(0.0);
    if travel <= 0.0 {
        return Some(0);
    }
    let anchor = grab_offset.unwrap_or(thumb_height * 0.5);
    let desired_thumb_top = (pointer_y - track_top - anchor).clamp(0.0, travel);
    let fraction_from_top = desired_thumb_top / travel;
    let offset = ((1.0 - fraction_from_top) * history_size as f32).round() as usize;
    Some(offset.min(history_size))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct GridSelection {
    start: usize,
    end: usize,
    /// True when the selection was created explicitly (double-click, triple-click,
    /// Select All, or drag movement), so even a one-cell range `(x, x)` stays active.
    explicit: bool,
}

impl GridSelection {
    fn range(self) -> Option<Range<usize>> {
        (self.explicit || self.start != self.end)
            .then_some(self.start.min(self.end)..self.start.max(self.end).saturating_add(1))
    }
}

struct Paste {
    text: String,
    tag: Option<String>,
    copy: bool,
}

/// Defers PTY resizes while a paste write is in flight and briefly after its
/// acknowledgement so Windows ConPTY / PSReadLine does not race a
/// `ResizePseudoConsole` triggered by the paste status banner against pasted
/// input bytes.
const PASTE_RESIZE_SETTLE: Duration = Duration::from_millis(350);

#[derive(Default)]
struct ResizeGate {
    pending: Option<TerminalSize>,
    deferred_until: Option<Instant>,
}

impl ResizeGate {
    fn hold_for_paste(&mut self, now: Instant) {
        self.deferred_until = Some(now + PASTE_RESIZE_SETTLE);
    }

    fn is_held(&self, paste_in_flight: bool, now: Instant) -> bool {
        paste_in_flight || self.deferred_until.is_some_and(|until| now < until)
    }

    fn request(
        &mut self,
        size: TerminalSize,
        paste_in_flight: bool,
        now: Instant,
    ) -> Option<TerminalSize> {
        if self.is_held(paste_in_flight, now) {
            self.pending = Some(size);
            None
        } else {
            self.deferred_until = None;
            self.pending = None;
            Some(size)
        }
    }

    fn flush(&mut self, paste_in_flight: bool, now: Instant) -> Option<TerminalSize> {
        if self.is_held(paste_in_flight, now) {
            return None;
        }
        self.deferred_until = None;
        self.pending.take()
    }
}

struct PendingPaste {
    paste: Paste,
    ticket: InputTicket,
    started: Instant,
}

pub struct TerminalGrid {
    session: Arc<Session>,
    screen: Arc<ScreenSnapshot>,
    revision: u64,
    focus: FocusHandle,
    confirmation_focus: FocusHandle,
    focus_confirmation: bool,
    visible: bool,
    selected: bool,
    bounds: Option<gpui_kit::Bounds<Pixels>>,
    cell_size: gpui_kit::Size<Pixels>,
    selection: Option<GridSelection>,
    dragging: bool,
    dragging_scrollbar: bool,
    scrollbar_grab_offset: Option<f32>,
    scroll_fraction: f32,
    last_bell_count: u64,
    bell_pending: bool,
    bell_flash_until: Option<Instant>,
    composition: String,
    composition_selection: Range<usize>,
    confirmation: Option<Paste>,
    pending: Option<PendingPaste>,
    resize_gate: ResizeGate,
    unsent_text: Option<String>,
    status: Option<String>,
    session_status: SessionStatus,
}

impl EventEmitter<GridEvent> for TerminalGrid {}

/// A shell that ran (and may since have exited) started in its directory; one
/// that failed or was closed before running did not.
fn started(status: &SessionStatus) -> Option<bool> {
    match status {
        SessionStatus::Starting => None,
        SessionStatus::Running | SessionStatus::Exited(_) => Some(true),
        SessionStatus::Failed(_) | SessionStatus::Closed => Some(false),
    }
}

impl TerminalGrid {
    pub fn new(session: Arc<Session>, cx: &mut Context<Self>) -> Self {
        let snapshot = session.snapshot();
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_millis(33))
                    .await;
                if this.update(cx, |this, cx| this.poll(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        let last_bell_count = snapshot.screen.bell_count;
        Self {
            session,
            screen: Arc::new(snapshot.screen),
            revision: snapshot.revision,
            focus: cx.focus_handle(),
            confirmation_focus: cx.focus_handle(),
            focus_confirmation: false,
            visible: false,
            selected: false,
            bounds: None,
            cell_size: gpui_kit::size(gpui_kit::px(8.0), gpui_kit::px(18.0)),
            selection: None,
            dragging: false,
            dragging_scrollbar: false,
            scrollbar_grab_offset: None,
            scroll_fraction: 0.0,
            last_bell_count,
            bell_pending: false,
            bell_flash_until: None,
            composition: String::new(),
            composition_selection: 0..0,
            confirmation: None,
            pending: None,
            resize_gate: ResizeGate::default(),
            unsent_text: None,
            status: None,
            session_status: snapshot.status,
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
    }

    /// Whether the shell actually started: `None` while the host has not yet
    /// reported, `Some(false)` when it never ran.
    pub fn started(&self) -> Option<bool> {
        started(&self.session_status)
    }

    pub fn launch_failure(&self) -> Option<&str> {
        match &self.session_status {
            SessionStatus::Failed(error) => Some(error),
            _ => None,
        }
    }

    pub fn set_visibility(&mut self, visible: bool, selected: bool, cx: &mut Context<Self>) {
        let becoming_visible = !self.visible && visible;
        if !visible || !selected {
            if let Some(paste) = self.confirmation.take() {
                cx.emit(GridEvent::PasteNotSent { tag: paste.tag });
            }
            self.focus_confirmation = false;
            self.dragging = false;
            self.dragging_scrollbar = false;
            self.scrollbar_grab_offset = None;
            if !self.composition.is_empty() {
                self.unsent_text = Some(std::mem::take(&mut self.composition));
                self.status = Some("Composition retained as unsent input.".into());
            }
            self.composition_selection = 0..0;
        }
        if becoming_visible {
            // Avoid firing stale bells that occurred while this terminal was hidden.
            self.last_bell_count = self.session.snapshot().screen.bell_count;
            self.bell_pending = false;
            self.bell_flash_until = None;
        }
        self.visible = visible;
        self.selected = selected;
        self.poll(cx);
    }

    pub(super) fn request_resize(&mut self, size: TerminalSize) {
        if let Some(size) = self
            .resize_gate
            .request(size, self.pending.is_some(), Instant::now())
        {
            let _ = self.session.resize(size);
        }
    }

    fn poll(&mut self, cx: &mut Context<Self>) {
        let revision = self.session.revision();
        if self.visible && self.revision != revision {
            let snapshot = self.session.snapshot();
            if snapshot.screen.working_directory != self.screen.working_directory
                && let Some(cwd) = snapshot
                    .screen
                    .working_directory
                    .as_ref()
                    .and_then(|path| path.to_str())
            {
                cx.emit(GridEvent::WorkingDirectory(cwd.into()));
            }
            if self.screen.size != snapshot.screen.size
                || self.screen.scroll_offset != snapshot.screen.scroll_offset
            {
                self.selection = None;
            }
            if self.session_status != snapshot.status {
                cx.emit(GridEvent::StatusChanged);
            }
            if snapshot.screen.bell_count > self.last_bell_count {
                self.last_bell_count = snapshot.screen.bell_count;
                self.bell_pending = true;
                self.bell_flash_until = Some(Instant::now() + BELL_FLASH_DURATION);
            }
            self.screen = Arc::new(snapshot.screen);
            self.session_status = snapshot.status;
            self.revision = snapshot.revision;
            cx.notify();
        }
        if self
            .bell_flash_until
            .is_some_and(|until| Instant::now() >= until)
        {
            self.bell_flash_until = None;
            cx.notify();
        }
        if let Some(pending) = self.pending.as_ref() {
            match self.session.input_status(&pending.ticket) {
                Some(InputStatus::Written) => {
                    let pending = self.pending.take().expect("checked pending paste");
                    self.resize_gate.hold_for_paste(Instant::now());
                    if pending.paste.copy && self.visible && self.selected {
                        cx.write_to_clipboard(ClipboardItem::new_string(pending.paste.text));
                    }
                    self.status =
                        Some("Paste written to the terminal. No Enter key was added.".into());
                    cx.emit(GridEvent::PasteWritten {
                        tag: pending.paste.tag,
                    });
                    cx.notify();
                }
                Some(InputStatus::Pending)
                    if pending.started.elapsed() < Duration::from_secs(10) => {}
                _ => {
                    let pending = self.pending.take().expect("checked pending paste");
                    self.status = Some(
                        "Paste delivery is uncertain. It will not be sent again automatically."
                            .into(),
                    );
                    cx.emit(GridEvent::PasteUncertain {
                        tag: pending.paste.tag,
                    });
                    cx.notify();
                }
            }
        }
        if let Some(size) = self
            .resize_gate
            .flush(self.pending.is_some(), Instant::now())
        {
            let _ = self.session.resize(size);
        }
    }

    /// A tag identifies an auxiliary prompt action, never a command to replay.
    pub fn paste(&mut self, text: String, tag: Option<String>, copy: bool, cx: &mut Context<Self>) {
        if !self.visible || !self.selected || self.pending.is_some() || self.confirmation.is_some()
        {
            self.status = Some("Finish the current paste before starting another.".into());
            cx.emit(GridEvent::PasteNotSent { tag });
            cx.notify();
            return;
        }
        self.send_paste(Paste { text, tag, copy }, false, cx);
    }

    fn send_paste(&mut self, paste: Paste, confirmed: bool, cx: &mut Context<Self>) {
        match self.session.paste(&paste.text, confirmed) {
            Ok(ticket) => {
                let now = Instant::now();
                self.pending = Some(PendingPaste {
                    paste,
                    ticket,
                    started: now,
                });
                self.resize_gate.hold_for_paste(now);
                self.status = Some("Waiting for the terminal write acknowledgement…".into());
                self.selection = None;
                self.poll(cx);
            }
            Err(InputError::ConfirmMultiline) => {
                self.confirmation = Some(paste);
                self.focus_confirmation = true;
            }
            Err(error) => {
                self.unsent_text = Some(paste.text);
                self.status = Some(error.to_string());
                cx.emit(GridEvent::PasteNotSent { tag: paste.tag });
            }
        }
        cx.notify();
    }

    fn selection_range(&self) -> Option<Range<usize>> {
        self.selection?.range()
    }

    fn copy(&self, cx: &mut Context<Self>) {
        if let Some(range) = self.selection_range() {
            cx.write_to_clipboard(ClipboardItem::new_string(self.screen.selected_text(range)));
        }
    }

    fn is_on_scrollbar(&self, position: Point<Pixels>) -> bool {
        self.screen.history_size > 0
            && self
                .bounds
                .is_some_and(|bounds| position.x >= bounds.right() - px(paint::SCROLLBAR_HIT_WIDTH))
    }

    fn begin_scrollbar_drag(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.bounds else {
            return;
        };
        let track_top = f32::from(bounds.top());
        let track_height = f32::from(bounds.size.height);
        let pointer_y = f32::from(position.y);
        let rows = usize::from(self.screen.size.rows());
        if let Some((thumb_offset, thumb_height)) = paint::scrollbar_thumb_geometry(
            track_height,
            rows,
            self.screen.history_size,
            self.screen.scroll_offset,
        ) {
            let thumb_top = track_top + thumb_offset;
            if pointer_y >= thumb_top && pointer_y <= thumb_top + thumb_height {
                // Grabbed the thumb itself: record offset without jumping the viewport.
                self.scrollbar_grab_offset = Some(pointer_y - thumb_top);
                return;
            }
        }
        self.scrollbar_grab_offset = None;
        self.scroll_scrollbar_to(position, cx);
    }

    fn scroll_scrollbar_to(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.bounds else {
            return;
        };
        if let Some(offset) = scrollbar_offset_for_pointer(
            f32::from(position.y),
            f32::from(bounds.top()),
            f32::from(bounds.size.height),
            usize::from(self.screen.size.rows()),
            self.screen.history_size,
            self.scrollbar_grab_offset,
        ) {
            self.session.scroll_to_offset(offset);
            self.selection = None;
            self.poll(cx);
        }
    }

    fn scroll_to_bottom(&mut self, cx: &mut Context<Self>) {
        self.session.scroll_to_bottom();
        self.selection = None;
        self.poll(cx);
        cx.notify();
    }

    fn position(&self, position: Point<Pixels>) -> usize {
        let Some(bounds) = self.bounds else {
            return 0;
        };
        let columns = usize::from(self.screen.size.columns());
        let rows = usize::from(self.screen.size.rows());
        let column = ((position.x - bounds.left()) / self.cell_size.width)
            .floor()
            .max(0.0) as usize;
        let row = ((position.y - bounds.top()) / self.cell_size.height)
            .floor()
            .max(0.0) as usize;
        row.min(rows - 1) * columns + column.min(columns - 1)
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !self.visible || !self.selected {
            return;
        }
        if self.confirmation.is_some() {
            window.focus(&self.confirmation_focus, cx);
            cx.stop_propagation();
            return;
        }
        let stroke = &event.keystroke;
        if crate::browser_view::keys::claimed(cx).contains(stroke) {
            return;
        }
        let modifiers = stroke.modifiers;
        let clipboard = if cfg!(target_os = "macos") {
            modifiers.platform
        } else {
            modifiers.control && modifiers.shift
        };
        if clipboard && stroke.key == "c" {
            self.copy(cx);
            cx.stop_propagation();
            return;
        }
        if clipboard && stroke.key == "v" {
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                self.paste(text, None, false, cx);
            }
            cx.stop_propagation();
            return;
        }
        if !self.composition.is_empty() || modifiers.platform {
            return;
        }
        if let Some(delta) = history_page_scroll_delta(
            stroke.key.as_str(),
            modifiers.shift,
            modifiers.control,
            modifiers.alt,
            modifiers.platform,
            self.screen.size.rows(),
        ) {
            self.session.scroll(delta);
            self.selection = None;
            cx.stop_propagation();
            self.poll(cx);
            return;
        }
        let key = match stroke.key.as_str() {
            "enter" | "return" => Key::Enter,
            "backspace" => Key::Backspace,
            "tab" => Key::Tab,
            "escape" => Key::Escape,
            "up" => Key::Up,
            "down" => Key::Down,
            "left" => Key::Left,
            "right" => Key::Right,
            "home" => Key::Home,
            "end" => Key::End,
            "insert" => Key::Insert,
            "delete" => Key::Delete,
            "pageup" => Key::PageUp,
            "pagedown" => Key::PageDown,
            "space" if modifiers.control => Key::Text(" "),
            key if key
                .strip_prefix('f')
                .and_then(|n| n.parse::<u8>().ok())
                .is_some_and(|n| (1..=12).contains(&n)) =>
            {
                Key::Function(stroke.key[1..].parse().expect("checked function key"))
            }
            // Native printable text, including AltGr and Option characters,
            // enters once through EntityInputHandler after IME commit.
            _ if native_text(
                stroke.key_char.as_deref(),
                modifiers.control,
                modifiers.alt,
                cfg!(target_os = "macos"),
            ) =>
            {
                return;
            }
            _ if modifiers.alt && !modifiers.control => {
                Key::Text(stroke.key_char.as_deref().unwrap_or(&stroke.key))
            }
            _ if modifiers.control => Key::Text(&stroke.key),
            _ => return,
        };
        if let Err(error) = self.session.key(
            key,
            Modifiers {
                control: modifiers.control,
                alt: modifiers.alt,
                shift: modifiers.shift,
            },
        ) {
            self.status = Some(error.to_string());
            window.play_system_bell();
        }
        self.selection = None;
        self.poll(cx);
        cx.stop_propagation();
        cx.notify();
    }
}

impl Render for TerminalGrid {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.bell_pending {
            self.bell_pending = false;
            window.play_system_bell();
        }
        if self.focus_confirmation && self.confirmation.is_some() {
            window.focus(&self.confirmation_focus, cx);
            self.focus_confirmation = false;
        }
        let mut root = v_flex().size_full().min_h_0();
        if let Some(paste) = &self.confirmation {
            root = root.child(v_flex().gap_2().p_2().border_1().border_color(cx.theme().border)
                .track_focus(&self.confirmation_focus).key_context("BuddyTerminalPaste")
                .on_key_down(cx.listener(|this,event:&KeyDownEvent,window,cx| {
                    match event.keystroke.key.as_str() {
                        "escape"=>{if let Some(paste)=this.confirmation.take(){cx.emit(GridEvent::PasteNotSent{tag:paste.tag});}this.focus(window,cx);cx.stop_propagation();cx.notify();}
                        "enter"|"return"=>{if this.visible&&this.selected&&let Some(paste)=this.confirmation.take(){this.send_paste(paste,true,cx);}this.focus(window,cx);cx.stop_propagation();cx.notify();}
                        _=>{}
                    }
                }))
                .child(format!("Paste {} lines? This shell does not bracket pastes, so line breaks may execute commands immediately.", paste.text.lines().count()))
                .child(h_flex().gap_2()
                    .child(Button::new("confirm-terminal-paste").label("Paste these lines").on_click(cx.listener(|this, _, window, cx| {
                        if this.visible && this.selected && let Some(paste) = this.confirmation.take() {
                            this.send_paste(paste, true, cx);
                            this.focus(window,cx);
                        }
                    })))
                    .child(Button::new("cancel-terminal-paste").label("Cancel").on_click(cx.listener(|this, _, window, cx| {
                        if let Some(paste)=this.confirmation.take(){cx.emit(GridEvent::PasteNotSent{tag:paste.tag});} this.focus(window,cx);cx.notify();
                    })))));
        }
        let mut body = div()
            .id("terminal-grid")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .role(Role::Terminal)
            .aria_label("Interactive terminal")
            .aria_description(self.screen.text())
            .track_focus(&self.focus)
            .key_context("BuddyTerminal")
            .on_action(cx.listener(|this, _: &MenuCopy, _, cx| {
                if this.visible && this.selected {
                    this.copy(cx);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &MenuPaste, _, cx| {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    this.paste(text, None, false, cx);
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &MenuSelectAll, _, cx| {
                if this.visible && this.selected {
                    let cells = usize::from(this.screen.size.columns())
                        * usize::from(this.screen.size.rows());
                    this.selection = Some(GridSelection {
                        start: 0,
                        end: cells.saturating_sub(1),
                        explicit: cells > 0,
                    });
                    this.status = Some("Visible terminal output selected.".into());
                    cx.notify();
                }
                cx.stop_propagation();
            }))
            .on_action(cx.listener(|this, _: &ShellTab, window, cx| {
                if this.confirmation.is_some() {
                    window.focus(&this.confirmation_focus, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.visible
                    && this.selected
                    && this.composition.is_empty()
                    && let Err(error) = this.session.key(Key::Tab, Modifiers::default())
                {
                    this.status = Some(error.to_string());
                }
                this.poll(cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ShellBackTab, window, cx| {
                if this.confirmation.is_some() {
                    window.focus(&this.confirmation_focus, cx);
                    cx.stop_propagation();
                    return;
                }
                if this.visible
                    && this.selected
                    && this.composition.is_empty()
                    && let Err(error) = this.session.key(
                        Key::Tab,
                        Modifiers {
                            shift: true,
                            ..Default::default()
                        },
                    )
                {
                    this.status = Some(error.to_string());
                }
                this.poll(cx);
                cx.stop_propagation();
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &FocusControls, _, cx| {
                if !this.composition.is_empty() {
                    this.unsent_text = Some(std::mem::take(&mut this.composition));
                    this.composition_selection = 0..0;
                    this.status = Some("Composition retained as unsent input.".into());
                }
                cx.emit(GridEvent::FocusControls);
                cx.stop_propagation();
            }))
            .on_key_down(cx.listener(Self::key_down))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    this.focus(window, cx);
                    cx.emit(GridEvent::Selected);
                    if this.is_on_scrollbar(event.position) {
                        this.dragging = false;
                        this.dragging_scrollbar = true;
                        this.begin_scrollbar_drag(event.position, cx);
                        cx.notify();
                        return;
                    }
                    let position = this.position(event.position);
                    match event.click_count.saturating_sub(1) % 3 {
                        0 => {
                            this.selection = Some(GridSelection {
                                start: position,
                                end: position,
                                explicit: false,
                            });
                            this.dragging = true;
                        }
                        1 => {
                            let (start, end) = this
                                .screen
                                .word_selection_at(position)
                                .unwrap_or((position, position));
                            this.selection = Some(GridSelection {
                                start,
                                end,
                                explicit: true,
                            });
                            this.dragging = false;
                        }
                        _ => {
                            let (start, end) = this
                                .screen
                                .logical_line_selection_at(position)
                                .unwrap_or((position, position));
                            this.selection = Some(GridSelection {
                                start,
                                end,
                                explicit: true,
                            });
                            this.dragging = false;
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, window, cx| {
                    this.focus(window, cx);
                    if this.visible {
                        this.selected = true;
                    }
                    cx.emit(GridEvent::Selected);
                    if this.selection_range().is_some() {
                        this.copy(cx);
                        this.selection = None;
                        this.status = Some("Selection copied to clipboard.".into());
                    } else if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    {
                        this.paste(text, None, false, cx);
                    }
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                if this.dragging_scrollbar {
                    this.scroll_scrollbar_to(event.position, cx);
                    cx.notify();
                } else if this.dragging
                    && let Some(sel) = this.selection
                {
                    let end = this.position(event.position);
                    this.selection = Some(GridSelection {
                        start: sel.start,
                        end,
                        explicit: sel.explicit || sel.start != end,
                    });
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.dragging = false;
                    this.dragging_scrollbar = false;
                    this.scrollbar_grab_offset = None;
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.dragging = false;
                    this.dragging_scrollbar = false;
                    this.scrollbar_grab_offset = None;
                }),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                let lines = match event.delta {
                    ScrollDelta::Lines(delta) => delta.y,
                    ScrollDelta::Pixels(delta) => delta.y / this.cell_size.height,
                };
                this.scroll_fraction += lines;
                let whole = this.scroll_fraction.trunc() as i32;
                this.scroll_fraction -= whole as f32;
                this.session.scroll(whole);
                this.selection = None;
                cx.stop_propagation();
                this.poll(cx);
            }))
            .child(paint::GridElement { grid: cx.entity() });
        if self.screen.scroll_offset > 0 {
            let offset = self.screen.scroll_offset;
            let history = self.screen.history_size.max(offset);
            body = body.child(
                h_flex()
                    .absolute()
                    .top_2()
                    .right(zpx(18.0))
                    .items_center()
                    .gap_2()
                    .px_2()
                    .py_1()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .text_size(zpx(11.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(format!("Scrollback {offset} / {history} lines")),
                    )
                    .child(
                        Button::new("terminal-scroll-to-bottom")
                            .small()
                            .label("Jump to bottom")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.scroll_to_bottom(cx);
                                this.focus(window, cx);
                            })),
                    ),
            );
        }
        root = root.child(body);
        match &self.session_status {
            SessionStatus::Exited(code) => {
                root=root.child(div().p_2().child(format!("Shell exited with code {code}. Its output is retained; use Restart shell to launch again.")));
            }
            // The pane presents launch failures with its own recovery controls.
            SessionStatus::Failed(_) => {}
            SessionStatus::Closed => {
                root = root.child(
                    div()
                        .p_2()
                        .child("Shell closed. Use Restart shell to launch again."),
                );
            }
            _ => {}
        }
        if let Some(status) = &self.status {
            root = root.child(div().text_size(zpx(12.0)).p_1().child(status.clone()));
        }
        if self.unsent_text.is_some() {
            root = root.child(
                Button::new("copy-unsent-terminal-input")
                    .label("Copy unsent input")
                    .on_click(cx.listener(|this, _, _, cx| {
                        if let Some(text) = this.unsent_text.take() {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                        cx.notify();
                    })),
            );
        }
        root
    }
}

#[cfg(test)]
mod tests {
    use super::{PASTE_RESIZE_SETTLE, ResizeGate, native_text};
    use buddy_core::terminal::TerminalSize;
    use std::time::{Duration, Instant};

    #[test]
    fn only_a_shell_that_ran_started_in_its_directory() {
        use super::{SessionStatus, started};
        assert_eq!(started(&SessionStatus::Starting), None);
        assert_eq!(started(&SessionStatus::Running), Some(true));
        assert_eq!(started(&SessionStatus::Exited(0)), Some(true));
        assert_eq!(started(&SessionStatus::Failed("spawn".into())), Some(false));
        assert_eq!(started(&SessionStatus::Closed), Some(false));
    }

    #[test]
    fn alt_commands_remain_distinct_from_altgr_option_and_committed_unicode_text() {
        assert!(!native_text(Some("f"), false, true, false));
        assert!(!native_text(Some("C"), true, false, false));
        assert!(native_text(Some("@"), true, true, false));
        assert!(native_text(Some("é"), false, true, false));
        assert!(native_text(Some("å"), false, true, true));
        assert!(native_text(Some("a"), false, false, false));
        assert!(!native_text(None, false, false, false));
    }

    #[test]
    fn resize_gate_defers_and_coalesces_during_paste_settle_window() {
        let mut gate = ResizeGate::default();
        let t0 = Instant::now();
        let initial = TerminalSize::new(22, 29).unwrap();
        let banner = TerminalSize::new(22, 26).unwrap();
        let final_size = TerminalSize::new(22, 25).unwrap();

        // Normal resizes pass through immediately.
        assert_eq!(gate.request(initial, false, t0), Some(initial));

        // While a paste is in flight, resizes are held and coalesced.
        gate.hold_for_paste(t0);
        assert_eq!(gate.request(banner, true, t0), None);
        assert_eq!(
            gate.flush(true, t0 + PASTE_RESIZE_SETTLE + Duration::from_secs(1)),
            None
        );

        // After the paste is acknowledged, resizes stay held for the settle window.
        let ack = t0 + Duration::from_millis(10);
        gate.hold_for_paste(ack);
        assert_eq!(
            gate.request(final_size, false, ack + Duration::from_millis(5)),
            None
        );
        assert_eq!(
            gate.flush(false, ack + PASTE_RESIZE_SETTLE - Duration::from_millis(1)),
            None
        );

        // Once the settle window elapses, the latest deferred size flushes once.
        let settled = ack + PASTE_RESIZE_SETTLE;
        assert_eq!(gate.flush(false, settled), Some(final_size));
        assert_eq!(gate.flush(false, settled + Duration::from_millis(10)), None);
    }

    #[test]
    fn shift_page_keys_scroll_history_without_capturing_plain_or_ctrl_page_keys() {
        use super::history_page_scroll_delta;
        assert_eq!(
            history_page_scroll_delta("pageup", true, false, false, false, 24),
            Some(23)
        );
        assert_eq!(
            history_page_scroll_delta("pagedown", true, false, false, false, 24),
            Some(-23)
        );
        assert_eq!(
            history_page_scroll_delta("pageup", false, false, false, false, 24),
            None
        );
        assert_eq!(
            history_page_scroll_delta("pageup", true, true, false, false, 24),
            None
        );
        assert_eq!(
            history_page_scroll_delta("pagedown", true, false, true, false, 24),
            None
        );
        assert_eq!(
            history_page_scroll_delta("home", true, false, false, false, 24),
            None
        );
    }

    #[test]
    fn scrollbar_geometry_and_pointer_mapping_span_bottom_to_top() {
        use super::{GridSelection, paint::scrollbar_thumb_geometry, scrollbar_offset_for_pointer};
        assert_eq!(scrollbar_thumb_geometry(200.0, 20, 0, 0), None);
        let (bottom_top, thumb_h) = scrollbar_thumb_geometry(200.0, 20, 80, 0).unwrap();
        assert!((thumb_h - 40.0).abs() < 0.01);
        assert!((bottom_top - 160.0).abs() < 0.01);
        let (top_top, _) = scrollbar_thumb_geometry(200.0, 20, 80, 80).unwrap();
        assert!(top_top.abs() < 0.01);

        // Track click at top/bottom/center maps cleanly over thumb travel.
        assert_eq!(
            scrollbar_offset_for_pointer(10.0, 10.0, 200.0, 20, 80, None),
            Some(80)
        );
        assert_eq!(
            scrollbar_offset_for_pointer(190.0, 10.0, 200.0, 20, 80, None),
            Some(0)
        );
        assert_eq!(
            scrollbar_offset_for_pointer(110.0, 10.0, 200.0, 20, 80, None),
            Some(40)
        );
        // Grabbing the thumb center at bottom (pointer=190, thumb_top=170, grab=20)
        // preserves offset 0 without jumping.
        assert_eq!(
            scrollbar_offset_for_pointer(190.0, 10.0, 200.0, 20, 80, Some(20.0)),
            Some(0)
        );

        // Short track (< 20 px) must not panic and caps thumb height to track height.
        let (short_top, short_h) = scrollbar_thumb_geometry(10.0, 20, 80, 40).unwrap();
        assert!((short_h - 10.0).abs() < 0.01);
        assert!(short_top.abs() < 0.01);
        assert_eq!(
            scrollbar_offset_for_pointer(5.0, 0.0, 10.0, 20, 80, None),
            Some(0)
        );

        // Single-cell explicit selection (double-click on a 1-char token) stays active,
        // while a plain single click without drag remains inactive.
        assert_eq!(
            GridSelection {
                start: 7,
                end: 7,
                explicit: false,
            }
            .range(),
            None
        );
        assert_eq!(
            GridSelection {
                start: 7,
                end: 7,
                explicit: true,
            }
            .range(),
            Some(7..8)
        );
    }
}
