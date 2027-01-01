//! The Appearance panel keeps interactive color pickers, filtered font dropdowns
//! with live previews, and explicit hex/name inputs with Save controls.
use super::*;
use crate::theme::BuddyPalette;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::color_picker::ColorPicker;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::{Hsla, SharedString, StatefulInteractiveElement as _, TestSupportExt as _};

const NON_UI_FONT_PATTERNS: &[&str] = &["emoji", "symbol", "webdings", "wingdings"];
const MONO_FONT_PATTERNS: &[&str] = &[
    "mono",
    "code",
    "consola",
    "courier",
    "fixed",
    "terminal",
    "hack",
    "fira",
    "jetbrains",
    "source code",
    "roboto mono",
    "ubuntu mono",
    "droid sans mono",
    "dejavu sans mono",
    "inconsolata",
    "menlo",
    "sf mono",
];

pub(super) fn hsla_to_hex(color: Hsla) -> String {
    let rgb = color.to_rgb();
    let r = (rgb.r.clamp(0.0, 1.0) * 255.0).round() as u8;
    let g = (rgb.g.clamp(0.0, 1.0) * 255.0).round() as u8;
    let b = (rgb.b.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{r:02x}{g:02x}{b:02x}")
}

pub(super) fn is_ui_font(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !NON_UI_FONT_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

pub(super) fn is_mono_font(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    MONO_FONT_PATTERNS
        .iter()
        .any(|pattern| lower.contains(pattern))
}

pub(super) fn filtered_ui_fonts(installed: &[String]) -> Vec<String> {
    let mut fonts: Vec<String> = installed
        .iter()
        .filter(|font| is_ui_font(font))
        .cloned()
        .collect();
    fonts.sort_unstable_by_key(|font| font.to_ascii_lowercase());
    fonts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    fonts
}

pub(super) fn filtered_mono_fonts(installed: &[String]) -> Vec<String> {
    let mut fonts: Vec<String> = installed
        .iter()
        .filter(|font| is_mono_font(font))
        .cloned()
        .collect();
    fonts.sort_unstable_by_key(|font| font.to_ascii_lowercase());
    fonts.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    // Promote Electron's default monospace faces to the top when installed.
    for preferred in ["Consolas", "Cascadia Code"] {
        if let Some(pos) = fonts.iter().position(|f| f.eq_ignore_ascii_case(preferred)) {
            let entry = fonts.remove(pos);
            fonts.insert(0, entry);
        }
    }
    fonts
}

/// Validates a typed or selected font name. UI fonts accept `"system-ui"`
/// (System Default) in addition to installed system fonts.
pub(super) fn accepted_font_name(
    family: &str,
    monospace: bool,
    installed: &[String],
) -> Option<String> {
    let trimmed = family.trim();
    if trimmed.is_empty() {
        return None;
    }
    if !monospace && trimmed.eq_ignore_ascii_case("system-ui") {
        return Some("system-ui".into());
    }
    installed
        .iter()
        .find(|font| font.eq_ignore_ascii_case(trimmed))
        .cloned()
}

fn preview_font_family(value: &str, monospace: bool, installed: &[String]) -> SharedString {
    let trimmed = value.trim();
    if !monospace && trimmed.eq_ignore_ascii_case("system-ui") {
        return gpui_kit::base::TypographyTokens::default().sans;
    }
    installed
        .iter()
        .find(|font| font.eq_ignore_ascii_case(trimmed))
        .map(|font| SharedString::from(font.clone()))
        .unwrap_or_else(|| {
            if monospace {
                gpui_kit::base::TypographyTokens::default().mono
            } else {
                gpui_kit::base::TypographyTokens::default().sans
            }
        })
}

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
        let picker = &self.color_pickers[id];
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
                    .items_center()
                    .gap(zpx(10.))
                    .child(
                        ColorPicker::new(picker)
                            .small()
                            .accessibility_label(format!("{label} color")),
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
        let installed_fonts = cx.text_system().all_font_names();
        let ui_fonts = filtered_ui_fonts(&installed_fonts);
        let mono_fonts = {
            let filtered = filtered_mono_fonts(&installed_fonts);
            if filtered.is_empty() {
                ui_fonts.clone()
            } else {
                filtered
            }
        };
        let mut font_row = h_flex().items_start().gap_4().flex_wrap();
        for (id, label, monospace, preview_id, sample_text, options) in [
            (
                "font",
                "Interface font",
                false,
                "font-preview-ui",
                "The quick brown fox jumps over the lazy dog",
                ui_fonts,
            ),
            (
                "mono-font",
                "Monospace font",
                true,
                "font-preview-mono",
                "const hello = \"world\"; // 0123456789",
                mono_fonts,
            ),
        ] {
            let current_value = self.value(id, cx);
            let picker_label =
                if !monospace && current_value.trim().eq_ignore_ascii_case("system-ui") {
                    "System Default (system-ui)".to_string()
                } else if current_value.trim().is_empty() {
                    format!("Choose {label}")
                } else {
                    current_value.clone()
                };
            let preview_family = preview_font_family(&current_value, monospace, &installed_fonts);
            let view = cx.entity().downgrade();
            let dropdown_options = options;
            let active_for_menu = current_value.clone();
            let column = v_flex()
                .flex_grow(1.)
                .flex_basis(zpx(290.))
                .min_w_0()
                .gap_2()
                .child(self.field(
                    id,
                    label,
                    move |this, family, cx| {
                        let installed = cx.text_system().all_font_names();
                        let Some(accepted) = accepted_font_name(&family, monospace, &installed)
                        else {
                            this.status = Some(
                                if monospace {
                                    "Choose a font installed on this computer."
                                } else {
                                    "Choose an installed system font or system-ui."
                                }
                                .into(),
                            );
                            cx.notify();
                            return;
                        };
                        this.local(
                            LocalEdit::Font {
                                monospace,
                                family: accepted,
                            },
                            cx,
                        );
                    },
                    cx,
                ))
                .child(
                    Button::new(format!("font-picker-{id}"))
                        .small()
                        .label(picker_label)
                        .accessibility_label(format!("Choose {label}"))
                        .icon(IconName::ChevronDown)
                        .disabled(self.busy)
                        .dropdown_menu(move |mut menu, _, _| {
                            menu = menu.scrollable(true).max_h(gpui_kit::px(280.));
                            if !monospace {
                                let view = view.clone();
                                let checked =
                                    active_for_menu.trim().eq_ignore_ascii_case("system-ui");
                                menu = menu.item(
                                    PopupMenuItem::new("System Default (system-ui)")
                                        .checked(checked)
                                        .on_click(move |_, _, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.local(
                                                    LocalEdit::Font {
                                                        monospace: false,
                                                        family: "system-ui".into(),
                                                    },
                                                    cx,
                                                );
                                            });
                                        }),
                                );
                            }
                            for font in &dropdown_options {
                                let view = view.clone();
                                let chosen = font.clone();
                                let checked = active_for_menu.trim().eq_ignore_ascii_case(font);
                                menu = menu.item(
                                    PopupMenuItem::new(font.clone()).checked(checked).on_click(
                                        move |_, _, cx| {
                                            let _ = view.update(cx, |this, cx| {
                                                this.local(
                                                    LocalEdit::Font {
                                                        monospace,
                                                        family: chosen.clone(),
                                                    },
                                                    cx,
                                                );
                                            });
                                        },
                                    ),
                                );
                            }
                            menu
                        }),
                )
                .child(
                    div()
                        .id(preview_id)
                        .aria_label(sample_text)
                        .px_3()
                        .py_2()
                        .rounded(zpx(6.))
                        .border_1()
                        .border_color(cx.theme().border)
                        .bg(cx.theme().secondary)
                        .font_family(preview_family)
                        .text_size(zpx(13.))
                        .text_color(cx.theme().foreground)
                        .child(sample_text)
                        .test_support(),
                );
            font_row = font_row.child(column);
        }
        content =
            content
                .child(font_row)
                .child(div().text_color(cx.theme().muted_foreground).child(
                    "Choose from installed fonts or system-ui. Pick a swatch or enter #RRGGBB.",
                ));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_ui_is_accepted_for_interface_font_and_fonts_are_filtered_like_electron() {
        let installed = vec![
            "Arial".to_string(),
            "Segoe UI Emoji".to_string(),
            "Webdings".to_string(),
            "Wingdings".to_string(),
            "Symbol".to_string(),
            "JetBrains Mono".to_string(),
            "Consolas".to_string(),
            "Cascadia Code".to_string(),
            "Inter".to_string(),
        ];

        assert_eq!(
            accepted_font_name("system-ui", false, &installed),
            Some("system-ui".into())
        );
        assert_eq!(
            accepted_font_name(" SYSTEM-UI ", false, &installed),
            Some("system-ui".into())
        );
        assert_eq!(accepted_font_name("system-ui", true, &installed), None);
        assert_eq!(
            accepted_font_name("inter", false, &installed),
            Some("Inter".into())
        );
        assert_eq!(accepted_font_name("Missing Font", false, &installed), None);

        let ui = filtered_ui_fonts(&installed);
        assert!(ui.contains(&"Arial".to_string()));
        assert!(ui.contains(&"Inter".to_string()));
        assert!(!ui.contains(&"Segoe UI Emoji".to_string()));
        assert!(!ui.contains(&"Webdings".to_string()));
        assert!(!ui.contains(&"Wingdings".to_string()));
        assert!(!ui.contains(&"Symbol".to_string()));

        let mono = filtered_mono_fonts(&installed);
        assert_eq!(mono[0], "Cascadia Code");
        assert_eq!(mono[1], "Consolas");
        assert!(mono.contains(&"JetBrains Mono".to_string()));
        assert!(!mono.contains(&"Arial".to_string()));
    }

    #[test]
    fn hsla_to_hex_roundtrips_buddy_palette_colors() {
        for hex in ["#0e639c", "#0078d4", "#1e1e1e", "#ffffff", "#8246af"] {
            let color = crate::theme::hex(hex);
            assert_eq!(hsla_to_hex(color), hex);
        }
    }

    #[gpui_kit::test]
    fn appearance_panel_renders_color_pickers_font_dropdowns_and_live_previews(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::test::TestWindowExt as _;
        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let mut config = buddy_core::config::AppConfig::default();
                config.ui.font_family = "system-ui".into();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = SettingsView::new(window, cx);
                        view.select_panel(Panel::Appearance);
                        view
                    })
                })
            }))
            .unwrap();
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert_eq!(view.read(cx).color_pickers.len(), 6);
            assert_eq!(
                window.find("font-picker-font").label(),
                Some("Choose Interface font")
            );
            assert_eq!(
                window.find("font-picker-mono-font").label(),
                Some("Choose Monospace font")
            );
            assert!(window.try_find("font-preview-ui").is_some());
            assert!(window.try_find("font-preview-mono").is_some());
        })
        .unwrap();
    }
}
