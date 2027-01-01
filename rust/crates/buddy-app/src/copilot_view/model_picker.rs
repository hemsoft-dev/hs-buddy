//! Reusable searchable Copilot model dropdown shared across Chat, Assistant,
//! and Crew start forms.
use std::rc::Rc;

use buddy_core::copilot_models::Model;
use gpui_kit::FontWeight;
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::button::{Button, ButtonCustomVariant, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::popover::Popover;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::{
    AnyElement, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, Window, div,
};

use crate::zoom::zpx;

/// Partition `models` into `(enabled, disabled)` entries matching `query`
/// against model ID or display name (case-insensitive).
pub(crate) fn filter_models<'a>(
    models: &'a [Model],
    query: &str,
) -> (Vec<&'a Model>, Vec<&'a Model>) {
    let q = query.trim().to_ascii_lowercase();
    let mut enabled = Vec::new();
    let mut disabled = Vec::new();
    for model in models {
        let matches = q.is_empty()
            || model.id.to_ascii_lowercase().contains(&q)
            || model.name.to_ascii_lowercase().contains(&q);
        if !matches {
            continue;
        }
        if model.is_disabled {
            disabled.push(model);
        } else {
            enabled.push(model);
        }
    }
    (enabled, disabled)
}

/// Format the trigger button label for the active model selection.
pub(crate) fn trigger_label(current_id: &str, models: &[Model], loading: bool) -> String {
    let trimmed = current_id.trim();
    if loading && trimmed.is_empty() {
        return "Loading models…".to_string();
    }
    if let Some(model) = models
        .iter()
        .find(|m| !trimmed.is_empty() && m.id.eq_ignore_ascii_case(trimmed))
    {
        return format!("{}{}", model.name, model.billing_label());
    }
    if !trimmed.is_empty() {
        return trimmed.to_string();
    }
    "Select model".to_string()
}

pub(crate) type SelectCallback = Rc<dyn Fn(String, &mut Window, &mut App)>;
pub(crate) type RefreshCallback = Rc<dyn Fn(&mut Window, &mut App)>;

pub(crate) struct ModelPickerProps {
    pub id_prefix: &'static str,
    pub current: String,
    pub models: Vec<Model>,
    pub search: Entity<InputState>,
    pub loading: bool,
    pub disabled: bool,
    pub compact: bool,
    pub error: Option<String>,
    pub on_select: SelectCallback,
    pub on_refresh: RefreshCallback,
}

/// Render a searchable model dropdown popover showing billing multipliers and
/// policy-disabled entries.
pub(crate) fn render_model_picker(props: ModelPickerProps) -> AnyElement {
    let ModelPickerProps {
        id_prefix,
        current,
        models,
        search,
        loading,
        disabled,
        compact,
        error,
        on_select,
        on_refresh,
    } = props;

    let label = format!("{} ▾", trigger_label(&current, &models, loading));
    let mut trigger = Button::new(format!("{id_prefix}-trigger"))
        .outline()
        .icon(Icon::new(IconName::Bot).size(zpx(13.0)))
        .label(label)
        .tooltip(if current.trim().is_empty() {
            "Choose a Copilot model".to_string()
        } else {
            format!("Copilot model: {}", current.trim())
        })
        .disabled(disabled);
    trigger = if compact {
        trigger.xsmall()
    } else {
        trigger.small()
    };

    Popover::new(format!("{id_prefix}-popover"))
        .trigger(trigger)
        .content(move |_, _, cx| {
            let theme = cx.theme();
            let muted = theme.muted_foreground;
            let border = theme.border;
            let danger = theme.danger;
            let query = search.read(cx).value().to_string();
            let (enabled, disabled_models) = filter_models(&models, &query);
            let row_style = ButtonCustomVariant::new(cx)
                .color(theme.transparent)
                .foreground(theme.foreground)
                .hover(theme.secondary)
                .active(theme.secondary)
                .shadow(false);

            let refresh_cb = on_refresh.clone();
            let mut list = v_flex()
                .id(format!("{id_prefix}-list"))
                .max_h(zpx(260.0))
                .overflow_y_scroll()
                .gap_1();

            if loading && models.is_empty() {
                list = list.child(
                    div()
                        .px_2()
                        .py_2()
                        .text_xs()
                        .text_color(muted)
                        .child("Loading available models…"),
                );
            } else if enabled.is_empty() && disabled_models.is_empty() {
                let empty_msg = if models.is_empty() {
                    "No models loaded for this account yet. Click Refresh to discover models."
                } else {
                    "No models match your search."
                };
                list = list.child(
                    div()
                        .px_2()
                        .py_2()
                        .text_xs()
                        .text_color(muted)
                        .child(empty_msg),
                );
            } else {
                for (idx, model) in enabled.iter().enumerate() {
                    let is_selected =
                        !current.trim().is_empty() && model.id.eq_ignore_ascii_case(current.trim());
                    let model_id = model.id.clone();
                    let select_cb = on_select.clone();
                    let search_clear = search.clone();
                    let billing = model.billing_label();
                    let show_id = !model.id.eq_ignore_ascii_case(&model.name);
                    list = list.child(
                        Button::new((id_prefix, idx))
                            .custom(row_style)
                            .selected(is_selected)
                            .toggled(is_selected)
                            .w_full()
                            .px_2()
                            .py_1()
                            .rounded(gpui_kit::px(4.0))
                            .child(
                                h_flex()
                                    .w_full()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        v_flex()
                                            .gap(zpx(1.0))
                                            .child(
                                                div()
                                                    .text_size(zpx(12.0))
                                                    .font_weight(if is_selected {
                                                        FontWeight::SEMIBOLD
                                                    } else {
                                                        FontWeight::MEDIUM
                                                    })
                                                    .child(format!(
                                                        "{}{}",
                                                        if is_selected { "✓ " } else { "" },
                                                        model.name
                                                    )),
                                            )
                                            .children(show_id.then(|| {
                                                div()
                                                    .text_size(zpx(10.0))
                                                    .text_color(muted)
                                                    .child(model.id.clone())
                                            })),
                                    )
                                    .children((!billing.is_empty()).then(|| {
                                        div()
                                            .px(zpx(6.0))
                                            .py(zpx(1.0))
                                            .rounded(zpx(4.0))
                                            .bg(theme.secondary)
                                            .border_1()
                                            .border_color(border)
                                            .text_size(zpx(10.0))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme.warning)
                                            .child(billing.trim_start_matches(" · ").to_string())
                                    })),
                            )
                            .on_click(move |_, window, cx| {
                                search_clear.update(cx, |state, cx| {
                                    if !state.value().is_empty() {
                                        state.set_value(String::new(), window, cx);
                                    }
                                });
                                select_cb(model_id.clone(), window, cx);
                            }),
                    );
                }

                if !disabled_models.is_empty() {
                    list = list.child(
                        div()
                            .px_2()
                            .pt_2()
                            .pb_1()
                            .border_t_1()
                            .border_color(border)
                            .text_size(zpx(10.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(muted)
                            .child("DISABLED BY POLICY"),
                    );
                    for (idx, model) in disabled_models.iter().enumerate() {
                        let billing = model.billing_label();
                        list = list.child(
                            Button::new(format!("{id_prefix}-disabled-{idx}"))
                                .custom(row_style)
                                .disabled(true)
                                .w_full()
                                .px_2()
                                .py_1()
                                .rounded(gpui_kit::px(4.0))
                                .child(
                                    h_flex()
                                        .w_full()
                                        .items_center()
                                        .justify_between()
                                        .gap_2()
                                        .child(
                                            div()
                                                .text_size(zpx(12.0))
                                                .text_color(muted)
                                                .child(format!("{}{billing}", model.name)),
                                        )
                                        .child(
                                            div()
                                                .text_size(zpx(10.0))
                                                .text_color(muted)
                                                .child("Policy disabled"),
                                        ),
                                ),
                        );
                    }
                }
            }

            let count_summary = if loading {
                "Refreshing…".to_string()
            } else if models.is_empty() {
                "Not loaded".to_string()
            } else if disabled_models.is_empty() {
                format!("{} available", enabled.len())
            } else {
                format!(
                    "{} available · {} disabled",
                    enabled.len(),
                    disabled_models.len()
                )
            };

            v_flex()
                .w(zpx(320.0))
                .gap_2()
                .p_2()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .flex_1()
                                .child(Input::new(&search).aria_label("Search models")),
                        )
                        .child(
                            Button::new(format!("{id_prefix}-refresh"))
                                .xsmall()
                                .icon(Icon::new(IconName::RefreshCw).size(zpx(12.0)))
                                .tooltip("Refresh available models")
                                .disabled(loading)
                                .on_click(move |_, window, cx| refresh_cb(window, cx)),
                        ),
                )
                .children(error.clone().map(|err| {
                    div()
                        .text_xs()
                        .text_color(danger)
                        .whitespace_normal()
                        .child(err)
                }))
                .child(list)
                .child(
                    h_flex()
                        .pt_1()
                        .border_t_1()
                        .border_color(border)
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(zpx(10.0))
                                .text_color(muted)
                                .child(count_summary),
                        )
                        .children((!current.trim().is_empty()).then(|| {
                            div()
                                .text_size(zpx(10.0))
                                .text_color(muted)
                                .child(current.trim().to_string())
                        })),
                )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_models() -> Vec<Model> {
        vec![
            Model {
                id: "gpt-4.1".into(),
                name: "GPT-4.1".into(),
                billing_multiplier: 1.0,
                is_disabled: false,
            },
            Model {
                id: "claude-opus-4.6".into(),
                name: "Claude Opus 4.6".into(),
                billing_multiplier: 3.0,
                is_disabled: false,
            },
            Model {
                id: "o3-restricted".into(),
                name: "o3 Restricted".into(),
                billing_multiplier: 5.0,
                is_disabled: true,
            },
        ]
    }

    #[test]
    fn filter_models_partitions_enabled_and_disabled_and_matches_name_or_id() {
        let models = sample_models();
        let (enabled, disabled) = filter_models(&models, "");
        assert_eq!(enabled.len(), 2);
        assert_eq!(disabled.len(), 1);
        assert_eq!(disabled[0].id, "o3-restricted");

        let (enabled, disabled) = filter_models(&models, "opus");
        assert_eq!(enabled.len(), 1);
        assert_eq!(enabled[0].id, "claude-opus-4.6");
        assert!(disabled.is_empty());

        let (enabled, disabled) = filter_models(&models, "o3-restricted");
        assert!(enabled.is_empty());
        assert_eq!(disabled.len(), 1);
    }

    #[test]
    fn trigger_label_shows_display_name_and_multiplier_when_loaded() {
        let models = sample_models();
        assert_eq!(
            trigger_label("claude-opus-4.6", &models, false),
            "Claude Opus 4.6 · 3x"
        );
        assert_eq!(trigger_label("gpt-4.1", &models, false), "GPT-4.1");
        assert_eq!(
            trigger_label("custom-model", &models, false),
            "custom-model"
        );
        assert_eq!(trigger_label("", &models, true), "Loading models…");
        assert_eq!(trigger_label("", &models, false), "Select model");
    }

    #[gpui_kit::test]
    fn chat_and_assistant_hydrate_models_from_catalogue_and_assistant_hides_raw_controls(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::copilot_view::chat::{ChatView, ModelCatalogue};
        use crate::settings::Settings;
        use gpui_kit::AppContext as _;
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

        let mut config = buddy_core::config::AppConfig::default();
        config.github.accounts = vec![buddy_core::config::GitHubAccount {
            username: "alice".into(),
            org: "acme".into(),
            repo_root: None,
            usage_provider: None,
            extra: Default::default(),
        }];
        config.copilot.gh_account = "alice".into();
        config.copilot.model = "o3-restricted".into();

        // Assistant side-panel mode hides raw tool checkbox and uses compact model dropdown trigger.
        let (handle, _) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config.clone()));
                ModelCatalogue::store(cx, "alice", sample_models());
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = ChatView::new(window, cx);
                        view.enable_sidebar_for_test();
                        view
                    })
                })
            }))
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(window.try_find("assistant-model-picker-trigger").is_some());
            assert!(window.try_find("copilot-allow-tools").is_none());
            // Auto-hydrated disabled model `o3-restricted` fell back to first enabled model `GPT-4.1`.
            assert!(!window.find_all_by_label("GPT-4.1 ▾").is_empty());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn cached_catalogue_falls_back_when_previous_account_model_is_absent(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::copilot_view::chat::{ChatView, ModelCatalogue};
        use crate::settings::Settings;
        use gpui_kit::AppContext as _;
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

        let mut config = buddy_core::config::AppConfig::default();
        config.github.accounts = vec![buddy_core::config::GitHubAccount {
            username: "bob".into(),
            org: "beta".into(),
            repo_root: None,
            usage_provider: None,
            extra: Default::default(),
        }];
        config.copilot.gh_account = "bob".into();
        // Model from a previous account that does not exist in bob's cached catalogue.
        config.copilot.model = "unavailable-model-id".into();

        let (handle, _) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config.clone()));
                ModelCatalogue::store(cx, "bob", sample_models());
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| ChatView::new(window, cx))
                })
            }))
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            assert!(!window.find_all_by_label("GPT-4.1 ▾").is_empty());
        })
        .unwrap();
    }
}
