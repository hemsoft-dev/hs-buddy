//! Port of `TitleBar.tsx`. The window is frameless, so File/Edit/View/Help
//! live here (see the Frameless Window rule in AGENTS.md). Edit items dispatch
//! the component library's own input actions so they act on the focused field.

use gpui_kit::assets::IconName;
use gpui_kit::base::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme, Icon, Selectable as _, Sizable as _, TitleBar, h_flex};
use gpui_kit::{
    Context, FontWeight, InteractiveElement, IntoElement, MouseButton, ParentElement, Styled,
    Window, div,
};

use crate::app::{About, BuddyApp, Quit, Reload, ResetZoom, ToggleFullScreen, ZoomIn, ZoomOut};
use crate::settings::Settings;
use crate::theme::BuddyPalette;
use crate::zoom::{self, scaled, zpx};

pub const TITLE_BAR_HEIGHT: f32 = 32.0;

fn brand(palette: &BuddyPalette) -> impl IntoElement + use<> {
    h_flex()
        .flex_shrink_0()
        .gap(zpx(6.0))
        .items_center()
        .whitespace_nowrap()
        .text_size(zpx(13.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(palette.gold)
        .child("HemSoft Developments")
        .child(Icon::new(IconName::Users).size(zpx(14.0)))
        .child(
            div()
                .text_size(zpx(14.0))
                .font_weight(FontWeight::BOLD)
                .text_color(palette.gold_soft)
                .child("BUDDY"),
        )
        .child(
            div()
                .text_size(zpx(10.0))
                .px(zpx(4.0))
                .rounded(zpx(3.0))
                .bg(palette.gold.opacity(0.10))
                .border_1()
                .border_color(palette.gold.opacity(0.25))
                .child(concat!("V", env!("BUDDY_VERSION"))),
        )
}

fn menu_button(id: &'static str, label: &'static str) -> Button {
    Button::new(id)
        .ghost()
        .compact()
        .h(zpx(24.0))
        .px(zpx(7.0))
        .accessibility_label(label)
        .child(div().text_size(zpx(13.0)).child(label))
}

/// Platform-correct tooltip for the TitleBar's Toggle Terminal button.
pub(crate) fn terminal_toggle_tooltip(macos: bool) -> &'static str {
    if macos {
        "Toggle Terminal (Cmd+`)"
    } else {
        "Toggle Terminal (Ctrl+`)"
    }
}

/// TitleBar background token from the active Buddy theme (`#333333` dark, `#dddddd` light).
pub(crate) fn title_bar_background(cx: &gpui_kit::App) -> gpui_kit::Hsla {
    cx.theme().title_bar
}

pub fn render(
    _app: &BuddyApp,
    window: &mut Window,
    cx: &mut Context<BuddyApp>,
) -> impl IntoElement + use<> {
    let palette = *BuddyPalette::global(cx);
    let (assistant_open, terminal_open) = {
        let ui = &Settings::global(cx).config.ui;
        (ui.assistant_open, ui.terminal_open)
    };
    let title_bar_bg = title_bar_background(cx);
    let theme = cx.theme();
    let foreground = theme.foreground;
    let border = theme.secondary;
    // Center against the window, including the platform controls. At narrow
    // widths leave room for the menus, window buttons and tool toggles.
    let show_brand = window.viewport_size().width >= scaled(cx, 760.0);
    let center = window.viewport_size().width * 0.5
        - gpui_kit::px(if cfg!(target_os = "macos") {
            80.0
        } else {
            12.0
        });

    let content = h_flex()
        .flex_1()
        .h_full()
        .items_center()
        .gap(zpx(10.0))
        .text_size(zpx(12.0))
        .text_color(foreground)
        .children(show_brand.then(|| {
            h_flex()
                .absolute()
                .left(center)
                .w_0()
                .h_full()
                .justify_center()
                .child(brand(&palette))
        }))
        .child(
            h_flex()
                .gap(zpx(2.0))
                .child(
                    menu_button("menu-file", "File")
                        .dropdown_menu(|menu, _, _| {
                            menu.menu("Open Folder...", Box::new(crate::explorer_view::OpenFolder))
                                .separator()
                                .menu("Exit", Box::new(Quit))
                        })
                        .on_open_change(menu_overlay),
                )
                .child(
                    menu_button("menu-edit", "Edit")
                        .dropdown_menu(|menu, _, _| {
                            menu.menu("Undo", Box::new(Undo))
                                .menu("Redo", Box::new(Redo))
                                .separator()
                                .menu("Cut", Box::new(Cut))
                                .menu("Copy", Box::new(Copy))
                                .menu("Paste", Box::new(Paste))
                                .separator()
                                .menu("Select All", Box::new(SelectAll))
                        })
                        .on_open_change(menu_overlay),
                )
                .child(
                    menu_button("menu-view", "View")
                        .dropdown_menu(|menu, _, _| {
                            menu.menu("Zoom In", Box::new(ZoomIn))
                                .menu("Zoom Out", Box::new(ZoomOut))
                                .menu("Reset Zoom", Box::new(ResetZoom))
                                .separator()
                                .menu("Reload Configuration", Box::new(Reload))
                                .separator()
                                .menu("Full Screen", Box::new(ToggleFullScreen))
                        })
                        .on_open_change(menu_overlay),
                )
                .child(
                    menu_button("menu-help", "Help")
                        .dropdown_menu(|menu, _, _| menu.menu("About Buddy", Box::new(About)))
                        .on_open_change(menu_overlay),
                ),
        )
        .child(div().flex_1())
        .child(
            h_flex()
                .gap(zpx(2.0))
                .pr(zpx(14.0))
                .child(
                    // Keep this button's press out of TitleBar's window-drag handler.
                    div()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            Button::new("toggle-terminal")
                                .ghost()
                                .xsmall()
                                .compact()
                                .w(zpx(42.0))
                                .child(Icon::new(IconName::SquareTerminal).size(zpx(14.0)))
                                .accessibility_label("Toggle Terminal")
                                .tooltip(terminal_toggle_tooltip(cfg!(target_os = "macos")))
                                .selected(terminal_open)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.toggle_terminal(window, cx);
                                })),
                        ),
                )
                .child(
                    Button::new("toggle-assistant")
                        .ghost()
                        .xsmall()
                        .compact()
                        .w(zpx(42.0))
                        .child(Icon::new(IconName::Sparkles).size(zpx(14.0)))
                        .accessibility_label("Toggle Copilot Assistant")
                        .tooltip(if cfg!(target_os = "macos") {
                            "Toggle Copilot Assistant (Cmd+Shift+A)"
                        } else {
                            "Toggle Copilot Assistant (Ctrl+Shift+A)"
                        })
                        .selected(assistant_open)
                        .on_click(cx.listener(|_, _, _, cx| {
                            BuddyApp::toggle_assistant(cx);
                            cx.notify();
                        })),
                ),
        );

    // The window controls are gpui-component's, 34px wide whatever the rem
    // size, so the bar itself stays at 100% (controls keep their fixed size,
    // as in VS Code) while its height and Buddy's content follow the zoom.
    let title_bar_height = scaled(cx, TITLE_BAR_HEIGHT);
    zoom::unzoomed(
        TitleBar::new()
            .h(title_bar_height)
            .bg(title_bar_bg)
            .border_color(border)
            .child(zoom::zoomed(cx, content)),
    )
}

/// An open menu drops over the content area, where a web page would hide it.
fn menu_overlay(open: &bool, _: &mut gpui_kit::Window, cx: &mut gpui_kit::App) {
    crate::browser_view::Overlays::set(*open, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::application_settings::LocalEdit;
    use buddy_core::config::{AppConfig, ThemeName};

    #[test]
    fn terminal_toggle_tooltip_uses_cmd_on_macos_and_ctrl_elsewhere() {
        assert_eq!(terminal_toggle_tooltip(true), "Toggle Terminal (Cmd+`)");
        assert_eq!(terminal_toggle_tooltip(false), "Toggle Terminal (Ctrl+`)");
    }

    #[gpui_kit::test]
    fn title_bar_uses_theme_title_bar_token_in_dark_and_light_modes(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for (mode, expected) in [
                (ThemeName::Dark, crate::theme::hex("#333333")),
                (ThemeName::Light, crate::theme::hex("#dddddd")),
            ] {
                let mut config = AppConfig::default();
                LocalEdit::Theme(mode).apply(&mut config).unwrap();
                crate::theme::install(&config, cx);
                let bg = title_bar_background(cx);
                assert_eq!(bg, expected, "unexpected title_bar color for {mode:?}");
                assert_ne!(
                    bg,
                    cx.theme().background,
                    "title_bar should contrast with theme.background in {mode:?}"
                );
            }
        });
    }
}
