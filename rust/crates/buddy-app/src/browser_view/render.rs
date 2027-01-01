//! Tab strip, toolbar, notices, and the area a native page is placed over.
use gpui_kit::assets::IconName;
use gpui_kit::base::Disableable;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Window, canvas, div,
};

use super::host::FindMode;
use super::{
    BrowserView, CONTEXT, CloseFindBar, CloseTab, FindInPage, NextTab, Notice, PreviousTab,
    ZOOM_DELTA, ZOOM_FAILED,
};
use crate::zoom::zpx;

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A bookmark opened from the list (a card click, Enter or Space) takes
        // the list, and the focus it held, off screen. Without a focused
        // element GPUI dispatches keys from the window root, outside the app's
        // context, so Alt zoom and the tab keys would do nothing until a click.
        // The browser keeps the keyboard instead, as Electron's window keeps
        // the keydown listener.
        let showed_home = std::mem::replace(&mut self.showed_home, self.active.is_none());
        if showed_home && self.active.is_some() && self.focus.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
        let content = match self.active {
            None => self.render_home(cx),
            Some(index) => self.render_tab(index, cx),
        };
        v_flex()
            .size_full()
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.cycle(true, cx)))
            .on_action(cx.listener(|this, _: &PreviousTab, _, cx| this.cycle(false, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.close_active(cx)))
            .on_action(cx.listener(|this, _: &FindInPage, window, cx| {
                this.open_find_bar(window, cx);
            }))
            .on_action(cx.listener(|this, _: &CloseFindBar, window, cx| {
                this.close_find_bar(window, cx);
            }))
            .debug_selector(|| "browser-view".into())
            .children((!self.global_tabs).then(|| self.render_strip(cx)))
            .when(self.full, |this| {
                this.child(self.render_notice(
                    Notice {
                        text: format!(
                            "Buddy keeps up to {} tabs. Close one to open another.",
                            buddy_core::browser::MAX_TABS
                        ),
                        offer: None,
                        trust_host: None,
                    },
                    NoticeKind::Tab,
                    false,
                    cx,
                ))
            })
            .child(content)
    }
}

impl BrowserView {
    fn render_strip(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let mut strip = h_flex()
            .id("browser-tabs")
            .w_full()
            .flex_shrink_0()
            .overflow_x_scroll()
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                tab_frame(self.active.is_none(), cx).child(
                    // Buttons, so Tab reaches every tab and Enter or Space selects it.
                    Button::new("browser-home")
                        .icon(IconName::Bookmark)
                        .label("Bookmarks")
                        .ghost()
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.take_keyboard(window, cx);
                            this.select(None, cx);
                        })),
                ),
            );
        for (index, tab) in self.tabs.iter().enumerate() {
            let full: SharedString = tab.label().to_string().into();
            strip = strip.child(
                tab_frame(self.active == Some(index), cx)
                    .child(
                        Button::new(("browser-tab", tab.id))
                            .icon(IconName::Globe)
                            .label(short(&full))
                            .ghost()
                            .small()
                            .tooltip(full.clone())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.take_keyboard(window, cx);
                                this.select(Some(index), cx);
                            })),
                    )
                    .child(
                        Button::new(("browser-close", tab.id))
                            .icon(IconName::X)
                            .ghost()
                            .xsmall()
                            .tooltip("Close tab")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.close(index, cx);
                            })),
                    ),
            );
        }
        strip
    }

    fn render_home(&self, cx: &mut Context<Self>) -> AnyElement {
        match &self.home {
            Some(home) => div()
                .flex_1()
                .min_h_0()
                .child(home.clone())
                .into_any_element(),
            None => div()
                .flex_1()
                .p_4()
                .text_color(cx.theme().muted_foreground)
                .child("Bookmarks open here.")
                .into_any_element(),
        }
    }

    fn render_tab(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[index];
        let id = tab.id;
        let view = cx.entity();
        let area = if tab.page.is_some() || tab.starting || tab.notice.is_none() {
            // The native page covers exactly this area once it exists.
            div()
                .id(("browser-page", id))
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    canvas(
                        move |bounds, _, cx| {
                            view.update(cx, |this, cx| {
                                if this.place(id, bounds) {
                                    this.sync(cx);
                                }
                            })
                        },
                        |_, _, _, _| {},
                    )
                    .size_full(),
                )
                .into_any_element()
        } else {
            div().flex_1().into_any_element()
        };
        v_flex()
            .flex_1()
            .min_h_0()
            .child(self.render_toolbar(index, cx))
            .when(self.find_open && tab.page.is_some(), |this| {
                this.child(self.render_find_bar(cx))
            })
            .when_some(tab.notice.clone(), |this, notice| {
                this.child(self.render_notice(notice, NoticeKind::Tab, tab.page.is_some(), cx))
            })
            // A zoom refusal has its own row, so the notice above keeps its offer.
            .when_some(tab.zoom_error.clone(), |this, error| {
                this.child(self.render_notice(
                    Notice {
                        text: format!("{ZOOM_FAILED} {error}"),
                        offer: None,
                        trust_host: None,
                    },
                    NoticeKind::Zoom,
                    true,
                    cx,
                ))
            })
            .child(area)
            .into_any_element()
    }

    fn render_find_bar(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme();
        h_flex()
            .id("browser-find-bar")
            .debug_selector(|| "browser-find-bar".into())
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap(zpx(6.))
            .px(zpx(8.))
            .py(zpx(4.))
            .bg(theme.tab_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                div().w(zpx(260.)).child(
                    Input::new(&self.find_input)
                        .small()
                        .aria_label("Find in page"),
                ),
            )
            .child(
                Button::new("browser-find-prev")
                    .icon(IconName::ChevronUp)
                    .ghost()
                    .small()
                    .tooltip("Previous match (Shift+Enter)")
                    .on_click(
                        cx.listener(|this, _, _, cx| this.find_in_page(FindMode::Previous, cx)),
                    ),
            )
            .child(
                Button::new("browser-find-next")
                    .icon(IconName::ChevronDown)
                    .ghost()
                    .small()
                    .tooltip("Next match (Enter)")
                    .on_click(cx.listener(|this, _, _, cx| this.find_in_page(FindMode::Next, cx))),
            )
            .child(div().flex_1())
            .child(
                Button::new("browser-find-close")
                    .icon(IconName::X)
                    .ghost()
                    .small()
                    .tooltip("Close find bar (Esc)")
                    .on_click(cx.listener(|this, _, window, cx| this.close_find_bar(window, cx))),
            )
    }

    fn render_toolbar(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let tab = &self.tabs[index];
        let live = tab.page.is_some();
        let can_back = tab.can_go_back();
        let can_forward = tab.can_go_forward();
        let trusted_host = tab
            .allowed_internal
            .as_ref()
            .map(|entry| entry.host.clone());
        let theme = cx.theme();
        h_flex()
            .w_full()
            .flex_shrink_0()
            .items_center()
            .gap(zpx(4.))
            .px(zpx(8.))
            .py(zpx(4.))
            .bg(theme.background)
            .border_b_1()
            .border_color(theme.border)
            .child(
                Button::new("browser-back")
                    .debug_selector(|| "browser-back".into())
                    .icon(IconName::ArrowLeft)
                    .ghost()
                    .small()
                    .tooltip("Back")
                    .disabled(!can_back)
                    .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
            )
            .child(
                Button::new("browser-forward")
                    .debug_selector(|| "browser-forward".into())
                    .icon(IconName::ArrowRight)
                    .ghost()
                    .small()
                    .tooltip("Forward")
                    .disabled(!can_forward)
                    .on_click(cx.listener(|this, _, _, cx| this.forward(cx))),
            )
            .child(if tab.loading {
                Button::new("browser-stop")
                    .debug_selector(|| "browser-stop".into())
                    .icon(IconName::X)
                    .ghost()
                    .small()
                    .tooltip("Stop loading")
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
                    .into_any_element()
            } else {
                Button::new("browser-reload")
                    .debug_selector(|| "browser-reload".into())
                    .icon(IconName::RefreshCw)
                    .ghost()
                    .small()
                    .tooltip(if live { "Reload" } else { "Try again" })
                    .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
                    .into_any_element()
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(zpx(6.))
                    .px(zpx(8.))
                    .py(zpx(4.))
                    .rounded(zpx(4.))
                    .bg(theme.foreground.opacity(0.05))
                    .text_color(theme.foreground)
                    .text_size(zpx(12.0))
                    .when(tab.loading, |this| {
                        this.child(
                            div()
                                .flex_shrink_0()
                                .text_color(theme.muted_foreground)
                                .child("Loading…"),
                        )
                    })
                    .child(
                        div()
                            .id("browser-url")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(tab.url.clone())),
                    ),
            )
            .when_some(trusted_host, |this, host| {
                this.child(
                    Button::new("browser-revoke-trust")
                        .debug_selector(|| "browser-revoke-trust".into())
                        .label("Trusted local")
                        .ghost()
                        .xsmall()
                        .tooltip(format!("Revoke local trust for {host}"))
                        .on_click(cx.listener(|this, _, _, cx| this.revoke_active_host_trust(cx))),
                )
            })
            .child(
                Button::new("browser-find")
                    .debug_selector(|| "browser-find".into())
                    .icon(IconName::Search)
                    .ghost()
                    .small()
                    .tooltip("Find in page")
                    .disabled(!live)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.find_open {
                            this.close_find_bar(window, cx);
                        } else {
                            this.open_find_bar(window, cx);
                        }
                    })),
            )
            .child(
                Button::new("browser-zoom-out")
                    .icon(IconName::Minus)
                    .ghost()
                    .small()
                    .tooltip("Zoom out")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(-ZOOM_DELTA, cx))),
            )
            .child(
                // Full foreground: muted, this 12px label measured 4.52:1 in dark.
                div()
                    .text_size(zpx(12.0))
                    .text_color(theme.foreground)
                    .child(format!("{:.0}%", self.shown_zoom() * 100.0)),
            )
            .child(
                Button::new("browser-zoom-in")
                    .icon(IconName::Plus)
                    .ghost()
                    .small()
                    .tooltip("Zoom in")
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_by(ZOOM_DELTA, cx))),
            )
            .child(
                Button::new("browser-external")
                    .icon(IconName::ExternalLink)
                    .ghost()
                    .small()
                    .tooltip("Open externally")
                    .on_click(cx.listener(|this, _, _, cx| this.open_externally(cx))),
            )
    }

    fn render_notice(
        &self,
        notice: Notice,
        kind: NoticeKind,
        live: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let theme = cx.theme();
        let mailto = notice
            .offer
            .as_ref()
            .is_some_and(|url| url.scheme() == "mailto");
        let (id, dismiss_id) = match kind {
            NoticeKind::Tab => ("browser-notice", "browser-notice-dismiss"),
            NoticeKind::Zoom => ("browser-zoom-notice", "browser-zoom-notice-dismiss"),
        };
        h_flex()
            .id(id)
            .debug_selector(move || id.into())
            .w_full()
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .py_2()
            // A stronger tint in dark, where 12% barely parted the strip from
            // the toolbar; the icon carries the warning color too.
            .bg(theme
                .warning
                .opacity(if theme.is_dark() { 0.24 } else { 0.12 }))
            .border_b_1()
            .border_color(theme.warning)
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size(zpx(16.0))
                    .text_color(theme.warning),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(zpx(13.0))
                    .child(SharedString::from(notice.text)),
            )
            .when_some(notice.trust_host, |this, host| {
                this.child(
                    Button::new("browser-notice-trust")
                        .debug_selector(|| "browser-notice-trust".into())
                        .label(format!("Trust {host} & open"))
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.trust_active_host(cx))),
                )
            })
            .when(notice.offer.is_some(), |this| {
                this.child(
                    Button::new("browser-notice-open")
                        .label(if mailto {
                            "Open in mail app"
                        } else {
                            "Open externally"
                        })
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.open_offer(cx))),
                )
            })
            .when(live, |this| {
                this.child(
                    Button::new(dismiss_id)
                        .icon(IconName::X)
                        .ghost()
                        .small()
                        .tooltip("Dismiss")
                        .on_click(cx.listener(move |this, _, _, cx| match kind {
                            NoticeKind::Tab => this.dismiss(cx),
                            NoticeKind::Zoom => this.dismiss_zoom_error(cx),
                        })),
                )
            })
    }
}

/// Which notice a row shows: the tab's own, or its page's zoom refusal.
#[derive(Clone, Copy)]
enum NoticeKind {
    Tab,
    Zoom,
}

/// A tab's frame in the strip; the selected one is marked like the shell's tabs.
impl BrowserView {
    /// A clicked tab brings the keyboard into the browser, unless it is
    /// already there (a tab chosen with Tab and Enter keeps its focus).
    fn take_keyboard(&self, window: &mut Window, cx: &mut App) {
        if !self.focus.contains_focused(window, cx) {
            window.focus(&self.focus, cx);
        }
    }
}

fn tab_frame(selected: bool, cx: &App) -> gpui_kit::Div {
    let theme = cx.theme();
    h_flex()
        .relative()
        .h(zpx(32.0))
        .flex_shrink_0()
        .gap_1()
        .px_1()
        .items_center()
        .border_r_1()
        .border_color(theme.border)
        // One selection marker: an accent underline of its own, so the
        // divider on the right keeps the border color.
        .when(selected, |this| {
            this.bg(theme.tab_active).child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .h(zpx(2.0))
                    .bg(theme.primary),
            )
        })
}

/// A page title short enough for the strip; the tooltip has all of it.
fn short(label: &str) -> SharedString {
    const MAX: usize = 28;
    if label.chars().count() <= MAX {
        return label.to_string().into();
    }
    let kept: String = label.chars().take(MAX - 1).collect();
    format!("{}\u{2026}", kept.trim_end()).into()
}
