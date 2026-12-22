//! The Appearance panel keeps the native editable values and explicit saves.
use super::*;
use crate::theme::BuddyPalette;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Icon, Sizable as _};

impl SettingsView {
    fn theme_tile(
        mode: ThemeName,
        label: &'static str,
        icon: IconName,
        active: bool,
        cx: &mut Context<Self>,
    ) -> Button {
        let theme = cx.theme();
        let palette = BuddyPalette::global(cx);
        Button::new(format!("theme-{label}"))
            .ghost()
            .compact()
            .size(zpx(80.))
            .border_2()
            .rounded(crate::zoom::scaled(cx, 8.))
            .bg(if active {
                theme.primary.opacity(0.2)
            } else {
                theme.secondary
            })
            .border_color(if active { theme.primary } else { theme.border })
            .selected(active)
            .accessibility_label(label)
            .child(
                v_flex()
                    .items_center()
                    .gap_2()
                    .text_size(zpx(13.))
                    .text_color(if active {
                        palette.text_heading
                    } else {
                        palette.text_secondary
                    })
                    .child(Icon::new(icon).size(zpx(20.)))
                    .child(label),
            )
            .on_click(cx.listener(move |this, _, _, cx| this.local(LocalEdit::Theme(mode), cx)))
    }

    fn color_cell(
        &self,
        group: &str,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        field: ColorField,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let theme = cx.theme();
        let palette = BuddyPalette::global(cx);
        let swatch = crate::theme::try_hex(&self.value(id, cx)).unwrap_or(theme.background);
        v_flex()
            .flex_grow(1.)
            .flex_basis(zpx(290.))
            .min_w_0()
            .gap_1()
            .px_3()
            .py(zpx(7.))
            .rounded(zpx(6.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .hover(|s| s.border_color(theme.primary))
            .child(
                h_flex()
                    .gap(zpx(10.))
                    .child(
                        div()
                            .size(zpx(32.))
                            .rounded(zpx(6.))
                            .border_1()
                            .border_color(theme.border)
                            .p(zpx(3.))
                            .child(div().size_full().rounded(zpx(4.)).bg(swatch)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.text_heading)
                                    .child(label),
                            )
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        Input::new(&self.fields[id])
                                            .small()
                                            .flex_1()
                                            .min_w(zpx(96.))
                                            .disabled(self.busy),
                                    )
                                    .child(
                                        Button::new(format!("save-{id}"))
                                            .small()
                                            .ghost()
                                            .label("Save")
                                            .accessibility_label(format!("Save {group} {label}"))
                                            .disabled(self.busy)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.local(
                                                    LocalEdit::Color(field, this.value(id, cx)),
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .text_size(zpx(11.))
                    .text_color(palette.text_secondary)
                    .child(hint),
            )
    }

    pub(super) fn appearance(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let config = Settings::global(cx).config.clone();
        let palette = *BuddyPalette::global(cx);
        let heading = |icon, text: &'static str| {
            h_flex()
                .gap_2()
                .text_size(zpx(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.text_heading)
                .child(Icon::new(icon).size(zpx(16.)))
                .child(text)
        };
        let mut content = v_flex()
            .gap(zpx(16.))
            .child(
                div()
                    .text_size(zpx(14.))
                    .text_color(palette.text_secondary)
                    .child(
                        "Customize how Buddy looks and feels. Save each edited value to apply it.",
                    ),
            )
            .child(
                v_flex()
                    .mt_4()
                    .gap_3()
                    .child(heading(IconName::Palette, "Theme"))
                    .child(
                        h_flex().gap_3().children(
                            [
                                (ThemeName::Dark, "Dark", IconName::Moon),
                                (ThemeName::Light, "Light", IconName::Sun),
                            ]
                            .into_iter()
                            .map(|(mode, label, icon)| {
                                Self::theme_tile(mode, label, icon, config.ui.theme == mode, cx)
                            }),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .mt_4()
                    .justify_between()
                    .child(heading(IconName::Palette, "Colors"))
                    .child(
                        Button::new("reset-appearance-colors")
                            .small()
                            .label("Reset")
                            .accessibility_label("Reset colors")
                            .icon(IconName::RotateCcw)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.local(
                                    LocalEdit::Theme(Settings::global(cx).config.ui.theme),
                                    cx,
                                )
                            })),
                    ),
            );
        for (group, fields) in [
            (
                "BRAND",
                [
                    (
                        "accent",
                        "Accent",
                        "Buttons, links, focus indicators",
                        ColorField::Accent,
                    ),
                    ("text", "Font", "Primary text and content", ColorField::Text),
                ],
            ),
            (
                "BACKGROUNDS",
                [
                    (
                        "background",
                        "Primary",
                        "Main content area",
                        ColorField::Background,
                    ),
                    (
                        "secondary",
                        "Secondary",
                        "Sidebar and cards",
                        ColorField::SecondaryBackground,
                    ),
                ],
            ),
            (
                "STATUS BAR",
                [
                    (
                        "status-background",
                        "Background",
                        "Status bar background",
                        ColorField::StatusBackground,
                    ),
                    (
                        "status-text",
                        "Text",
                        "Status bar text and icons",
                        ColorField::StatusText,
                    ),
                ],
            ),
        ] {
            content = content.child(
                v_flex()
                    .gap_2()
                    .pb_2()
                    .child(
                        div()
                            .text_size(zpx(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.text_secondary)
                            .child(group),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .flex_wrap()
                            .children(fields.into_iter().map(|(id, label, hint, field)| {
                                self.color_cell(group, id, label, hint, field, cx)
                            })),
                    ),
            );
        }
        content = content.child(heading(IconName::Type, "Fonts"));
        let mut font_row = h_flex().items_start().gap_4().flex_wrap();
        for (id, label, monospace) in [
            ("font", "Interface font", false),
            ("mono-font", "Monospace font", true),
        ] {
            let column = v_flex()
                .flex_grow(1.)
                .flex_basis(zpx(290.))
                .gap_2()
                .child(self.field(
                    id,
                    label,
                    move |this, family, cx| {
                        if !cx
                            .text_system()
                            .all_font_names()
                            .iter()
                            .any(|font| font.eq_ignore_ascii_case(family.trim()))
                        {
                            this.status = Some("Choose a font installed on this computer.".into());
                            cx.notify();
                            return;
                        }
                        this.local(LocalEdit::Font { monospace, family }, cx);
                    },
                    cx,
                ));
            let query = self.value(id, cx).to_lowercase();
            let mut fonts = cx.text_system().all_font_names();
            fonts.sort_unstable();
            fonts.dedup();
            font_row = font_row.child(
                column.child(
                    h_flex().flex_wrap().gap_2().children(
                        fonts
                            .into_iter()
                            .filter(|font| query.is_empty() || font.to_lowercase().contains(&query))
                            .take(8)
                            .enumerate()
                            .map(|(index, font)| {
                                Button::new(format!("font-choice-{id}-{index}"))
                                    .label(font.clone())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.pending_fields.push((id.into(), font.clone()));
                                        this.local(
                                            LocalEdit::Font {
                                                monospace,
                                                family: font.clone(),
                                            },
                                            cx,
                                        );
                                    }))
                            }),
                    ),
                ),
            );
        }
        content = content.child(font_row).child(
            div()
                .text_color(cx.theme().muted_foreground)
                .child("Use an installed system font name. Color values use #RRGGBB."),
        );
        for card in buddy_core::dashboard::DASHBOARD_CARDS {
            let visible = config.is_dashboard_card_visible(card.key());
            content = content.child(
                Button::new(format!("card-{}", card.key()))
                    .label(format!(
                        "{}: {}",
                        card.title(),
                        if visible { "visible" } else { "hidden" }
                    ))
                    .selected(visible)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.local(
                            LocalEdit::DashboardCard {
                                id: card.key().into(),
                                visible: !Settings::global(cx)
                                    .config
                                    .is_dashboard_card_visible(card.key()),
                            },
                            cx,
                        );
                    })),
            );
        }
        content
    }
}
