//! Shared tree chrome for the resizable section sidebar.
use crate::zoom::zpx;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme, Icon, Selectable, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement,
    StatefulInteractiveElement, Styled, div,
};

pub fn panel(title: &str, cx: &App) -> Div {
    panel_with_actions(title, div(), cx)
}

pub fn panel_with_actions(title: &str, actions: impl IntoElement, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex()
        .size_full()
        .min_h_0()
        .bg(theme.sidebar)
        .text_color(theme.sidebar_foreground)
        .child(
            h_flex()
                .h(zpx(34.))
                .flex_shrink_0()
                .px(zpx(12.))
                .border_b_1()
                .border_color(theme.background)
                .text_size(zpx(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .justify_between()
                .child(title.to_uppercase())
                .child(actions),
        )
}

pub fn tree() -> impl gpui_kit::ParentElement + IntoElement + Styled {
    v_flex()
        .id("sidebar-tree")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(zpx(8.))
        .py(zpx(3.))
}

pub fn group(icon: IconName, label: &'static str, cx: &App) -> Div {
    h_flex()
        .h(zpx(28.))
        .flex_shrink_0()
        .gap(zpx(5.))
        .pl(zpx(14.))
        .text_size(zpx(13.))
        .font_weight(FontWeight::MEDIUM)
        .child(
            Icon::new(icon)
                .size(zpx(15.))
                .text_color(cx.theme().muted_foreground),
        )
        .child(label)
}

pub fn folder(label: &'static str, icon: IconName, cx: &App) -> Div {
    h_flex()
        .h(zpx(28.))
        .flex_shrink_0()
        .gap(zpx(4.))
        .text_size(zpx(13.))
        .font_weight(FontWeight::MEDIUM)
        .child(
            Icon::new(IconName::ChevronDown)
                .size(zpx(12.))
                .text_color(cx.theme().muted_foreground),
        )
        .child(
            Icon::new(icon)
                .size(zpx(15.))
                .text_color(cx.theme().muted_foreground),
        )
        .child(label)
}

/// Use a full-width child so the Kit's centered button label does not
/// center each row independently or override its font and icon sizes.
pub fn row(
    id: impl Into<ElementId>,
    icon: IconName,
    label: &str,
    active: bool,
    compact: bool,
    cx: &App,
) -> Button {
    let theme = cx.theme();
    Button::new(id)
        .ghost()
        .compact()
        .w_full()
        .flex_shrink_0()
        .h(zpx(if compact { 28. } else { 32. }))
        .px(zpx(4.))
        .rounded_none()
        .selected(active)
        .accessibility_label(label.to_owned())
        .when(active, |s| {
            s.bg(theme.primary).text_color(theme.primary_foreground)
        })
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .pl(zpx(18.))
                .gap(zpx(6.))
                .child(Icon::new(icon).size(zpx(14.)).flex_shrink_0())
                .child(
                    div()
                        .min_w_0()
                        .text_ellipsis()
                        .text_size(zpx(if compact { 13. } else { 16. }))
                        .child(label.to_owned()),
                ),
        )
}
