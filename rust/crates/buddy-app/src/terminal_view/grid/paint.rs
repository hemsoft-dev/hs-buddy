use buddy_core::terminal::{CellColor, ScreenSnapshot, TerminalSize};
use gpui_kit::component::ActiveTheme;
use gpui_kit::{
    App, Bounds, ContentMask, Element, ElementId, ElementInputHandler, Entity, FontStyle,
    FontWeight, GlobalElementId, Hsla, InspectorElementId, LayoutId, PaintQuad, Pixels, Point,
    ShapedLine, Style, TextAlign, TextRun, UnderlineStyle, Window, fill, point, px, relative, rgb,
    size,
};

use super::TerminalGrid;

pub(super) const SCROLLBAR_WIDTH: f32 = 8.0;
pub(super) const SCROLLBAR_INSET: f32 = 2.0;
pub(super) const SCROLLBAR_HIT_WIDTH: f32 = SCROLLBAR_WIDTH + SCROLLBAR_INSET * 2.0;

pub(super) struct GridElement {
    pub grid: Entity<TerminalGrid>,
}

pub(super) struct Prepaint {
    lines: Vec<(ShapedLine, Point<Pixels>)>,
    backgrounds: Vec<PaintQuad>,
    scrollbar: Vec<PaintQuad>,
    cursor: Option<PaintQuad>,
    height: Pixels,
    background: Hsla,
}

/// Computes `(thumb_top_offset, thumb_height)` within a `track_height`-pixel
/// vertical scrollbar track for a terminal with `rows` visible rows,
/// `history_size` scrollback rows, and `scroll_offset` lines scrolled up.
pub(super) fn scrollbar_thumb_geometry(
    track_height: f32,
    rows: usize,
    history_size: usize,
    scroll_offset: usize,
) -> Option<(f32, f32)> {
    if history_size == 0 || rows == 0 || track_height <= 0.0 {
        return None;
    }
    let total = (history_size + rows) as f32;
    let thumb_height = ((rows as f32 / total) * track_height)
        .max(20.0)
        .min(track_height);
    let clamped_offset = scroll_offset.min(history_size) as f32;
    let fraction_from_top = 1.0 - (clamped_offset / history_size as f32);
    let travel = (track_height - thumb_height).max(0.0);
    Some((travel * fraction_from_top, thumb_height))
}

fn color(
    value: CellColor,
    screen: &ScreenSnapshot,
    foreground: Hsla,
    background: Hsla,
    light: bool,
) -> Hsla {
    let index = match value {
        CellColor::Rgb(r, g, b) => {
            return rgb((u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)).into();
        }
        CellColor::Palette(index) => usize::from(index),
    };
    if let Some(Some([r, g, b])) = screen.colors.get(index) {
        return rgb((u32::from(*r) << 16) | (u32::from(*g) << 8) | u32::from(*b)).into();
    }
    const DARK: [u32; 16] = [
        0x1e1e1e, 0xcd3131, 0x0dbc79, 0xe5e510, 0x2472c8, 0xbc3fbc, 0x11a8cd, 0xe5e5e5, 0x666666,
        0xf14c4c, 0x23d18b, 0xf5f543, 0x3b8eea, 0xd670d6, 0x29b8db, 0xffffff,
    ];
    const LIGHT: [u32; 16] = [
        0x222222, 0xa31515, 0x008000, 0x795e26, 0x0451a5, 0xaf00db, 0x007f7f, 0x666666, 0x808080,
        0xd02020, 0x008000, 0x795e26, 0x0060c0, 0xaf00db, 0x007f7f, 0x999999,
    ];
    match index {
        0..=15 => rgb(if light { LIGHT[index] } else { DARK[index] }).into(),
        16..=231 => {
            let index = index - 16;
            let level = |value| if value == 0 { 0 } else { 55 + value * 40 };
            rgb(((level(index / 36) << 16) | (level(index / 6 % 6) << 8) | level(index % 6)) as u32)
                .into()
        }
        232..=255 => {
            let value = (8 + (index - 232) * 10) as u32;
            rgb((value << 16) | (value << 8) | value).into()
        }
        257 => background,
        _ => foreground,
    }
}

impl Element for GridElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Prepaint {
        let theme = cx.theme();
        let foreground = theme.foreground;
        let default_foreground = foreground;
        let background = theme.background;
        let selection_color = theme.primary;
        let muted_foreground = theme.muted_foreground;
        let light = background.l > 0.5;
        let mut font = window.text_style().font();
        font.family = theme.mono_font_family.clone();
        let font_size = crate::zoom::scaled(cx, 14.0);
        let height = crate::zoom::scaled(cx, 20.0);
        let base = TextRun {
            len: 1,
            font: font.clone(),
            color: foreground,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let width = window
            .text_system()
            .shape_line("M".into(), font_size, std::slice::from_ref(&base), None)
            .width
            .max(px(1.0));
        // Reserve a constant scrollbar gutter so entering/leaving the alternate
        // screen or crossing the first scrollback line never triggers a PTY resize.
        let scrollbar_reserve = px(SCROLLBAR_WIDTH + SCROLLBAR_INSET * 2.0);
        let usable_width = (bounds.size.width - scrollbar_reserve).max(width);
        let columns = (usable_width / width).floor().clamp(2.0, 240.0) as u16;
        let rows = (bounds.size.height / height).floor().clamp(2.0, 100.0) as u16;
        self.grid.update(cx, |grid, _| {
            grid.bounds = Some(bounds);
            grid.cell_size = size(width, height);
            if let Ok(size) = TerminalSize::new(columns, rows) {
                grid.request_resize(size);
            }
        });
        let grid = self.grid.read(cx);
        let screen = grid.screen.clone();
        let selected = grid.selection_range();
        let mut result = Prepaint {
            lines: Vec::new(),
            backgrounds: Vec::new(),
            scrollbar: Vec::new(),
            cursor: None,
            height,
            background,
        };
        for cell in &screen.cells {
            let position = point(
                bounds.left() + width * cell.column as f32,
                bounds.top() + height * cell.row as f32,
            );
            let mut foreground = color(
                cell.style.foreground,
                &screen,
                foreground,
                background,
                light,
            );
            let mut cell_background = color(
                cell.style.background,
                &screen,
                default_foreground,
                background,
                light,
            );
            if cell.style.inverse {
                std::mem::swap(&mut foreground, &mut cell_background);
            }
            if cell.style.dim {
                foreground.a *= 0.65;
            }
            let index = cell.row * usize::from(screen.size.columns()) + cell.column;
            if selected
                .as_ref()
                .is_some_and(|range| index < range.end && index + cell.width > range.start)
            {
                cell_background = selection_color;
                cell_background.a = 0.35;
            }
            if cell_background != background {
                result.backgrounds.push(fill(
                    Bounds::new(position, size(width * cell.width as f32, height)),
                    cell_background,
                ));
            }
            if cell.style.hidden || cell.text.is_empty() || cell.text == " " {
                continue;
            }
            let mut font = font.clone();
            if cell.style.bold {
                font.weight = FontWeight::BOLD;
            }
            if cell.style.italic {
                font.style = FontStyle::Italic;
            }
            let run = TextRun {
                len: cell.text.len(),
                font,
                color: foreground,
                background_color: None,
                underline: cell.style.underline.then_some(UnderlineStyle {
                    color: Some(foreground),
                    thickness: px(1.0),
                    wavy: false,
                }),
                strikethrough: cell
                    .style
                    .strikeout
                    .then_some(gpui_kit::StrikethroughStyle {
                        thickness: px(1.0),
                        color: Some(foreground),
                    }),
            };
            result.lines.push((
                window
                    .text_system()
                    .shape_line(cell.text.clone().into(), font_size, &[run], None),
                position,
            ));
        }
        if let Some((row, column)) = screen.cursor {
            let position = point(
                bounds.left() + width * column as f32,
                bounds.top() + height * row as f32,
            );
            if grid.focus.is_focused(window) {
                let mut cursor = foreground;
                cursor.a = 0.35;
                result.cursor = Some(fill(Bounds::new(position, size(width, height)), cursor));
            }
            if !grid.composition.is_empty() {
                let run = TextRun {
                    len: grid.composition.len(),
                    underline: Some(UnderlineStyle {
                        color: Some(foreground),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..base
                };
                result.lines.push((
                    window.text_system().shape_line(
                        grid.composition.clone().into(),
                        font_size,
                        &[run],
                        None,
                    ),
                    position,
                ));
            }
        }
        let track_height = f32::from(bounds.size.height);
        if let Some((thumb_offset, thumb_height)) = scrollbar_thumb_geometry(
            track_height,
            usize::from(screen.size.rows()),
            screen.history_size,
            screen.scroll_offset,
        ) {
            let track_x = bounds.right() - px(SCROLLBAR_WIDTH + SCROLLBAR_INSET);
            let mut track_color = muted_foreground;
            track_color.a = 0.12;
            result.scrollbar.push(fill(
                Bounds::new(
                    point(track_x, bounds.top()),
                    size(px(SCROLLBAR_WIDTH), bounds.size.height),
                ),
                track_color,
            ));
            let mut thumb_color = if screen.scroll_offset > 0 {
                selection_color
            } else {
                muted_foreground
            };
            thumb_color.a = if screen.scroll_offset > 0 { 0.78 } else { 0.45 };
            result.scrollbar.push(fill(
                Bounds::new(
                    point(track_x, bounds.top() + px(thumb_offset)),
                    size(px(SCROLLBAR_WIDTH), px(thumb_height)),
                ),
                thumb_color,
            ));
        }
        if grid
            .bell_flash_until
            .is_some_and(|until| std::time::Instant::now() < until)
        {
            let mut bell_color = selection_color;
            bell_color.a = 0.55;
            let edge = px(2.0);
            result.scrollbar.push(fill(
                Bounds::new(bounds.origin, size(bounds.size.width, edge)),
                bell_color,
            ));
            result.scrollbar.push(fill(
                Bounds::new(
                    point(bounds.left(), bounds.bottom() - edge),
                    size(bounds.size.width, edge),
                ),
                bell_color,
            ));
        }
        result
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut Prepaint,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus = self.grid.read(cx).focus.clone();
        window.handle_input(
            &focus,
            ElementInputHandler::new(bounds, self.grid.clone()),
            cx,
        );
        window.with_content_mask(Some(ContentMask { bounds }), |window| {
            window.paint_quad(fill(bounds, state.background));
            for background in state.backgrounds.drain(..) {
                window.paint_quad(background);
            }
            for (line, position) in &state.lines {
                let _ = line.paint(*position, state.height, TextAlign::Left, None, window, cx);
            }
            if let Some(cursor) = state.cursor.take() {
                window.paint_quad(cursor);
            }
            for quad in state.scrollbar.drain(..) {
                window.paint_quad(quad);
            }
        });
    }
}
