//! Native forms share the shell's settings model and the incumbent backend.
mod account_help;
mod actions;
mod activity;
#[cfg(test)]
mod activity_tests;
mod appearance;
mod audio_dialog;
mod copilot;
#[cfg(test)]
mod parity_tests;

use std::collections::BTreeMap;
use std::future::Future;

use buddy_core::application_settings::{
    ColorField, LocalEdit, RECENTLY_MERGED_DAYS, REFRESH_MINUTES, SyncedEdit,
};
use buddy_core::config::{GitHubConfig, ThemeName, UsageProvider};
use buddy_core::settings_backend::{self, BackendCommand, BackendError, SettingsSnapshot};
use gpui_kit::FontWeight;
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::IndexPath;
use gpui_kit::component::Sizable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::color_picker::{ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::searchable_list::SearchableVec;
use gpui_kit::component::select::{Select, SelectEvent, SelectState};
use gpui_kit::component::{ActiveTheme, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    Styled, Window, div,
};

use crate::notification_audio::SoundPreview;
use crate::runtime::Runtime;
use crate::settings::Settings;
use crate::zoom::zpx;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Panel {
    Accounts,
    Appearance,
    PullRequests,
    Copilot,
    Notifications,
    Weather,
    Advanced,
}

const PANELS: [(Panel, &str); 7] = [
    (Panel::Accounts, "Accounts"),
    (Panel::Appearance, "Appearance"),
    (Panel::PullRequests, "Pull requests"),
    (Panel::Copilot, "Copilot"),
    (Panel::Notifications, "Notifications"),
    (Panel::Weather, "Weather"),
    (Panel::Advanced, "Advanced"),
];

pub struct SettingsView {
    pub(crate) shell_navigation: bool,
    on_category_open: activity::OnOpen,
    panel: Panel,
    fields: BTreeMap<String, Entity<InputState>>,
    field_baselines: BTreeMap<String, String>,
    color_pickers: BTreeMap<&'static str, Entity<ColorPickerState>>,
    syncing_color_pickers: bool,
    /// Color picker currently originating a drag/selection so `install_pending`
    /// updates its `#RRGGBB` input without rewriting its HSLA sliders back from 8-bit hex.
    skip_picker_sync: Option<&'static str>,
    color_save_generation: u64,
    /// Audio file chosen while another Settings operation was busy; saved once idle.
    pending_sound_save: Option<String>,
    status: Option<String>,
    backend_warning: Option<String>,
    busy: bool,
    started: bool,
    must_reload: bool,
    snapshot: Option<SettingsSnapshot>,
    pending_snapshot: Option<(SettingsSnapshot, bool)>,
    confirm_remove: Option<String>,
    pollen_configured: Option<bool>,
    pending_key_clear: bool,
    pending_fields: Vec<(String, String)>,
    preview: SoundPreview,
    preview_generation: u64,
    preview_playing: bool,
    confirm_reset: bool,
    key_generation: u64,
    models: Vec<buddy_core::copilot_models::Model>,
    /// The account `models` was loaded for. The list is offered only while
    /// that is still the saved account, however the account changed.
    models_account: String,
    /// When `models_account` is empty ("Use active CLI account"), the resolved
    /// `gh` login that answered the currently installed catalog.
    models_resolved_cli_account: Option<String>,
    models_loading: bool,
    /// Dedicated Copilot model discovery error and status (never clobbers `self.status`).
    models_error: Option<String>,
    models_status: Option<String>,
    /// Deduplicates automatic model discovery per `(saved_account, active_cli_account)`.
    models_requested_key: Option<(String, Option<String>)>,
    /// Advanced by each account choice or explicit refresh, so a model list
    /// requested for an earlier account or request is never installed later.
    models_generation: u64,
    default_model_select: Entity<SelectState<SearchableVec<copilot::ModelChoice>>>,
    premium_model_select: Entity<SelectState<SearchableVec<copilot::ModelChoice>>>,
    pending_model_selects: bool,
    /// The `gh` login the Copilot picker's first choice names, once read.
    active_cli_account: Option<String>,
    cli_account_generation: u64,
    /// Validated cached-data storage summary displayed in Settings > Advanced.
    cache_stats: buddy_core::data_cache::StorageStats,
}

pub enum SettingsEvent {
    ClearCache,
}
impl gpui_kit::EventEmitter<SettingsEvent> for SettingsView {}

impl SettingsView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let config = Settings::global(cx).config.clone();
        let default_model_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        let premium_model_select = cx.new(|cx| {
            SelectState::new(SearchableVec::new(Vec::new()), None, window, cx).searchable(true)
        });
        cx.subscribe(
            &default_model_select,
            |this, _, event: &SelectEvent<SearchableVec<copilot::ModelChoice>>, cx| {
                if let SelectEvent::Confirm(Some(id)) = event {
                    this.handle_model_select(false, id.clone(), cx);
                }
            },
        )
        .detach();
        cx.subscribe(
            &premium_model_select,
            |this, _, event: &SelectEvent<SearchableVec<copilot::ModelChoice>>, cx| {
                if let SelectEvent::Confirm(Some(id)) = event {
                    this.handle_model_select(true, id.clone(), cx);
                }
            },
        )
        .detach();
        let mut this = Self {
            on_category_open: std::rc::Rc::new(activity::record),
            shell_navigation: false,
            panel: if config.github.accounts.is_empty() {
                Panel::Accounts
            } else {
                Panel::Appearance
            },
            fields: BTreeMap::new(),
            field_baselines: BTreeMap::new(),
            color_pickers: BTreeMap::new(),
            syncing_color_pickers: false,
            skip_picker_sync: None,
            color_save_generation: 0,
            pending_sound_save: None,
            status: None,
            backend_warning: None,
            busy: false,
            started: false,
            must_reload: false,
            snapshot: None,
            pending_snapshot: None,
            confirm_remove: None,
            pollen_configured: None,
            pending_key_clear: false,
            pending_fields: Vec::new(),
            preview: SoundPreview::default(),
            preview_generation: 0,
            preview_playing: false,
            confirm_reset: false,
            key_generation: 0,
            models: Vec::new(),
            models_account: String::new(),
            models_resolved_cli_account: None,
            models_loading: false,
            models_error: None,
            models_status: None,
            models_requested_key: None,
            models_generation: 0,
            default_model_select,
            premium_model_select,
            pending_model_selects: true,
            active_cli_account: None,
            cli_account_generation: 0,
            cache_stats: crate::data_cache::storage_stats(cx),
        };
        for (id, field, initial) in [
            ("accent", ColorField::Accent, config.ui.accent_color.clone()),
            ("text", ColorField::Text, config.ui.font_color.clone()),
            (
                "background",
                ColorField::Background,
                config.ui.bg_primary.clone(),
            ),
            (
                "secondary",
                ColorField::SecondaryBackground,
                config.ui.bg_secondary.clone(),
            ),
            (
                "status-background",
                ColorField::StatusBackground,
                config.ui.status_bar_bg.clone(),
            ),
            (
                "status-text",
                ColorField::StatusText,
                config.ui.status_bar_fg.clone(),
            ),
        ] {
            this.add_color_picker(id, field, &initial, window, cx);
        }
        for (id, value) in [
            ("username", String::new()),
            ("organization", String::new()),
            ("accent", config.ui.accent_color),
            ("text", config.ui.font_color),
            ("background", config.ui.bg_primary),
            ("secondary", config.ui.bg_secondary),
            ("status-background", config.ui.status_bar_bg),
            ("status-text", config.ui.status_bar_fg),
            ("font", config.ui.font_family),
            ("mono-font", config.ui.mono_font_family),
            ("enterprise", config.ui.enterprise_slug),
            ("model", config.copilot.model),
            ("premium-model", config.copilot.premium_model),
            ("sound", config.notifications.review_complete_sound_path),
            ("pollen", String::new()),
        ] {
            this.add_field(id, value, window, cx);
        }
        this
    }

    fn add_color_picker(
        &mut self,
        id: &'static str,
        field: ColorField,
        initial_hex: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial =
            crate::theme::try_hex(initial_hex).unwrap_or_else(|| crate::theme::hex("#0e639c"));
        let picker = cx.new(|cx| ColorPickerState::new(window, cx).default_value(initial));
        cx.subscribe(&picker, move |this, _, event: &ColorPickerEvent, cx| {
            if this.syncing_color_pickers {
                return;
            }
            if let ColorPickerEvent::Change(Some(color)) = event {
                let hex = appearance::hsla_to_hex(*color);
                // Show the updated hex in the text input immediately without
                // writing back into the picker's HSLA sliders during a drag.
                this.skip_picker_sync = Some(id);
                this.pending_fields.push((id.into(), hex.clone()));
                this.color_save_generation = this.color_save_generation.wrapping_add(1);
                let generation = this.color_save_generation;
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(std::time::Duration::from_millis(150))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if this.color_save_generation != generation {
                            return;
                        }
                        this.skip_picker_sync = Some(id);
                        this.local(LocalEdit::Color(field, hex), cx);
                    });
                })
                .detach();
            }
        })
        .detach();
        self.color_pickers.insert(id, picker);
    }

    fn sync_color_picker(
        &mut self,
        id: &str,
        hex: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(picker) = self.color_pickers.get(id).cloned() else {
            return;
        };
        let Some(color) = crate::theme::try_hex(hex) else {
            return;
        };
        self.syncing_color_pickers = true;
        picker.update(cx, |state, cx| state.set_value(color, window, cx));
        self.syncing_color_pickers = false;
    }

    fn add_field(
        &mut self,
        id: impl Into<String>,
        value: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = id.into();
        self.field_baselines.insert(id.clone(), value.clone());
        let masked = id == "pollen";
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).masked(masked);
            state.set_value(value, window, cx);
            state
        });
        let stop_audio = id == "sound";
        let color_id = self
            .color_pickers
            .contains_key(id.as_str())
            .then(|| id.clone());
        cx.subscribe_in(&input, window, move |this, _, event, window, cx| {
            if matches!(event, InputEvent::Change) {
                if stop_audio {
                    this.stop_preview();
                }
                if let Some(color_id) = &color_id
                    && this.skip_picker_sync != Some(color_id.as_str())
                {
                    let current = this.value(color_id, cx);
                    this.sync_color_picker(color_id, &current, window, cx);
                }
                cx.notify();
            }
        })
        .detach();
        self.fields.insert(id, input);
    }

    fn value(&self, id: &str, cx: &App) -> String {
        self.fields
            .get(id)
            .map(|field| field.read(cx).value().to_string())
            .unwrap_or_default()
    }

    fn run<T: Send + 'static>(
        &self,
        cx: &mut Context<Self>,
        future: impl Future<Output = T> + Send + 'static,
        apply: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let origin = self.panel;
        let rx = Runtime::global(cx).spawn(future);
        cx.spawn(async move |this, cx| {
            if let Ok(value) = rx.await {
                this.update(cx, |this, cx| {
                    let current_feedback = this.status.clone();
                    apply(this, value, cx);
                    if !this.busy
                        && let Some(path) = this.pending_sound_save.take()
                    {
                        this.save_sound(path, cx);
                    }
                    if this.panel != origin {
                        this.status = current_feedback;
                    }
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    fn local(&mut self, edit: LocalEdit, cx: &mut Context<Self>) {
        let sound_request = if let LocalEdit::NotificationEnabled(value) = &edit {
            Some(*value)
        } else {
            None
        };
        if let Some(value) = sound_request {
            crate::settings::sound_diagnostic::record(
                "local-enter",
                Settings::global(cx)
                    .config
                    .notifications
                    .play_sound_on_review_complete,
                Some(value),
                None,
            );
        }
        let result = Settings::try_update(cx, |config| edit.apply(config));
        if let Some(value) = sound_request {
            crate::settings::sound_diagnostic::record(
                "local-result",
                Settings::global(cx)
                    .config
                    .notifications
                    .play_sound_on_review_complete,
                Some(value),
                Some(result.is_ok()),
            );
        }
        self.status = Some(match result {
            Ok(()) => {
                if matches!(edit, LocalEdit::Theme(_)) {
                    self.queue_color_fields(cx);
                } else {
                    let id = match &edit {
                        LocalEdit::Color(field, _) => Some(match field {
                            ColorField::Accent => "accent",
                            ColorField::Text => "text",
                            ColorField::Background => "background",
                            ColorField::SecondaryBackground => "secondary",
                            ColorField::StatusBackground => "status-background",
                            ColorField::StatusText => "status-text",
                        }),
                        LocalEdit::Font { monospace, .. } => {
                            Some(if *monospace { "mono-font" } else { "font" })
                        }
                        LocalEdit::EnterpriseSlug(_) => Some("enterprise"),
                        LocalEdit::NotificationSound(_) => Some("sound"),
                        _ => None,
                    };
                    if let Some(id) = id
                        && let Some((_, value)) =
                            actions::local_field_values(&Settings::global(cx).config)
                                .into_iter()
                                .find(|(key, _)| *key == id)
                    {
                        self.queue_saved_field(id, value.clone());
                    }
                }
                "Saved".into()
            }
            Err(error) => error.to_string(),
        });
        cx.notify();
    }

    fn load_backend(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = Some("Loading accounts and synced settings…".into());
        let url = buddy_core::convex_data::convex_url();
        self.run(
            cx,
            async move { settings_backend::load(&url).await },
            |this, result, _| {
                this.busy = false;
                match result {
                    Ok(snapshot) => {
                        this.pending_snapshot = Some((snapshot, true));
                        this.must_reload = false;
                        this.backend_warning = None;
                        this.status = Some("Settings reloaded".into());
                    }
                    Err(error) => {
                        this.status = None;
                        this.backend_warning = Some(error.to_string());
                    }
                }
            },
        );
    }

    /// Convex acknowledged a write but rereading it failed: show the saved
    /// value instead of the cached one, so the controls match what is stored.
    fn show_acknowledged(&mut self, edit: &SyncedEdit) {
        if let Some(snapshot) = self.snapshot.as_mut() {
            edit.apply_to(&mut snapshot.pr, &mut snapshot.copilot);
        }
    }

    fn backend(&mut self, command: BackendCommand, cx: &mut Context<Self>) {
        if self.busy || self.must_reload {
            return;
        }
        self.busy = true;
        self.status = Some("Saving…".into());
        let url = buddy_core::convex_data::convex_url();
        let mirror = command.clone();
        self.run(
            cx,
            async move { settings_backend::apply(&url, command).await },
            move |this, result, cx| {
                this.busy = false;
                match result {
                    Ok(receipt) => {
                        let local_result = if let BackendCommand::Preference(edit) = &mirror {
                            Settings::try_update(cx, |config| edit.apply_mirror(config))
                        } else {
                            Ok(())
                        };
                        if local_result.is_ok()
                            && let BackendCommand::Preference(edit) = &mirror
                        {
                            let config = &Settings::global(cx).config;
                            let field = match edit {
                                SyncedEdit::CopilotModel(_) => {
                                    Some(("model", config.copilot.model.clone()))
                                }
                                SyncedEdit::PremiumModel(_) => {
                                    Some(("premium-model", config.copilot.premium_model.clone()))
                                }
                                _ => None,
                            };
                            if let Some((id, value)) = field {
                                this.queue_saved_field(id, value);
                            }
                        }
                        this.status = Some(if let Err(error) = local_result {
                            let warning =
                                format!("Saved to Convex. Local settings need reload: {error}");
                            this.backend_warning = Some(warning.clone());
                            warning
                        } else if receipt.snapshot.is_none() {
                            let warning =
                                "Saved to Convex. Reload to refresh the displayed settings."
                                    .to_string();
                            this.backend_warning = Some(warning.clone());
                            warning
                        } else {
                            "Saved".into()
                        });
                        if let Some(snapshot) = receipt.snapshot {
                            this.pending_snapshot = Some((snapshot, false));
                        } else if let BackendCommand::Preference(edit) = &mirror {
                            this.show_acknowledged(edit);
                            if matches!(edit, SyncedEdit::CopilotAccount(_)) {
                                this.forget_models();
                                this.maybe_auto_load_models(cx);
                            } else if matches!(
                                edit,
                                SyncedEdit::CopilotModel(_) | SyncedEdit::PremiumModel(_)
                            ) {
                                this.pending_model_selects = true;
                            }
                        }
                        if matches!(
                            &mirror,
                            BackendCommand::Preference(
                                SyncedEdit::CopilotModel(_) | SyncedEdit::PremiumModel(_)
                            )
                        ) {
                            this.pending_model_selects = true;
                        }
                        this.confirm_remove = None;
                    }
                    Err(error) => {
                        this.must_reload = error == BackendError::UnknownSaveResult;
                        if this.must_reload || error == BackendError::Unavailable {
                            this.backend_warning = Some(error.to_string());
                        }
                        this.status = Some(
                            if matches!(
                                &mirror,
                                BackendCommand::UpdateAccount {
                                    provider: Some(_),
                                    ..
                                }
                            ) {
                                format!("Provider choice saved locally. {error}")
                            } else {
                                error.to_string()
                            },
                        );
                        if this.must_reload {
                            this.status = None;
                        }
                        if matches!(
                            &mirror,
                            BackendCommand::Preference(
                                SyncedEdit::CopilotModel(_) | SyncedEdit::PremiumModel(_)
                            )
                        ) {
                            this.pending_model_selects = true;
                        }
                    }
                }
            },
        );
    }

    fn install_pending(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.snapshot.is_none() {
            for account in Settings::global(cx).config.github.accounts.clone() {
                let id = format!("repo-local-{}", GitHubConfig::override_key(&account));
                if !self.fields.contains_key(&id) {
                    self.add_field(id, account.repo_root.unwrap_or_default(), window, cx);
                }
            }
        }
        let skip_picker = self.skip_picker_sync.take();
        for (id, value) in std::mem::take(&mut self.pending_fields) {
            if let Some(field) = self.fields.get(&id) {
                let prev_skip = self.skip_picker_sync;
                if skip_picker == Some(id.as_str()) {
                    self.skip_picker_sync = skip_picker;
                }
                field.update(cx, |input, cx| input.set_value(value.clone(), window, cx));
                self.skip_picker_sync = prev_skip;
            }
            if skip_picker != Some(id.as_str()) {
                self.sync_color_picker(&id, &value, window, cx);
            }
        }
        if self.pending_key_clear {
            self.pending_key_clear = false;
            self.fields["pollen"].update(cx, |input, cx| {
                input.set_value("", window, cx);
                input.set_masked(true, window, cx);
            });
        }
        if let Some((snapshot, replace_drafts)) = self.pending_snapshot.take() {
            let previous_copilot = self.saved_copilot(cx);
            let mirror_result = Settings::try_update(cx, |config| snapshot.apply_mirror(config));
            if let Err(error) = mirror_result {
                self.backend_warning = Some(format!(
                    "Loaded from Convex. Local account mirror needs retry: {error}"
                ));
                self.status = None;
            }
            for record in &snapshot.accounts {
                let id = format!("repo-{}", record.id);
                if replace_drafts || !self.fields.contains_key(&id) {
                    self.add_field(id, record.repo_root.clone().unwrap_or_default(), window, cx);
                }
            }
            self.fields.retain(|key, _| {
                !key.starts_with("repo-")
                    || snapshot
                        .accounts
                        .iter()
                        .any(|record| key == &format!("repo-{}", record.id))
            });
            self.field_baselines
                .retain(|key, _| self.fields.contains_key(key));
            if replace_drafts {
                for (id, value) in [
                    ("model", snapshot.copilot.model.clone()),
                    ("premium-model", snapshot.copilot.premium_model.clone()),
                ] {
                    self.field_baselines.insert(id.into(), value.clone());
                    self.fields[id].update(cx, |input, cx| input.set_value(value, window, cx));
                }
            }
            let account_changed = previous_copilot.gh_account != snapshot.copilot.gh_account;
            let models_changed = previous_copilot.model != snapshot.copilot.model
                || previous_copilot.premium_model != snapshot.copilot.premium_model;
            self.snapshot = Some(snapshot);
            if account_changed {
                self.forget_models();
                self.maybe_auto_load_models(cx);
            } else if models_changed {
                self.pending_model_selects = true;
            }
        }
        if self.pending_model_selects {
            self.pending_model_selects = false;
            self.sync_model_selects(window, cx);
        }
    }

    fn sync_model_selects(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let saved = self.saved_copilot(cx);
        let models = self.current_models(cx).to_vec();
        let default_choices = copilot::model_choices_for(&models, &saved.model);
        let default_index = default_choices
            .iter()
            .position(|choice| choice.id == saved.model)
            .map(IndexPath::new);
        self.default_model_select.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(default_choices), window, cx);
            select.set_selected_index(default_index, window, cx);
        });
        let premium_choices = copilot::model_choices_for(&models, &saved.premium_model);
        let premium_index = premium_choices
            .iter()
            .position(|choice| choice.id == saved.premium_model)
            .map(IndexPath::new);
        self.premium_model_select.update(cx, |select, cx| {
            select.set_items(SearchableVec::new(premium_choices), window, cx);
            select.set_selected_index(premium_index, window, cx);
        });
        self.refresh_disabled_model_warning(cx);
    }

    /// Keep the configured-disabled-model banner in sync with the saved models
    /// whenever a loaded catalog is present (clearing it once an enabled
    /// replacement is saved).
    fn refresh_disabled_model_warning(&mut self, cx: &App) {
        const PREFIX: &str = "The configured model '";
        let models = self.current_models(cx);
        if models.is_empty() {
            return;
        }
        let saved = self.saved_copilot(cx);
        let disabled_saved = [saved.model.trim(), saved.premium_model.trim()]
            .into_iter()
            .find(|id| {
                !id.is_empty()
                    && models
                        .iter()
                        .any(|model| model.id == *id && model.is_disabled)
            });
        match disabled_saved {
            Some(id)
                if self.models_error.is_none()
                    || self
                        .models_error
                        .as_deref()
                        .is_some_and(|message| message.starts_with(PREFIX)) =>
            {
                self.models_error = Some(format!(
                    "{PREFIX}{id}' is disabled by policy for this account. Choose an enabled model."
                ));
            }
            None if self
                .models_error
                .as_deref()
                .is_some_and(|message| message.starts_with(PREFIX)) =>
            {
                self.models_error = None;
            }
            _ => {}
        }
    }

    fn field<F: Fn(&mut Self, String, &mut Context<Self>) + 'static>(
        &self,
        id: &'static str,
        label: &'static str,
        save: F,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<F> {
        let input = self.fields[id].clone();
        let disabled = self.busy
            || (["model", "premium-model"].contains(&id)
                && (self.must_reload || self.snapshot.is_none()));
        v_flex().gap_2().child(div().child(label)).child(
            h_flex()
                .gap_2()
                .child(
                    Input::new(&input)
                        .when(id == "pollen", |input| input.mask_toggle())
                        .disabled(disabled)
                        .flex_1(),
                )
                .child(
                    Button::new(format!("save-{id}"))
                        .label("Save")
                        .disabled(disabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let value = this.value(id, cx);
                            save(this, value, cx);
                        })),
                ),
        )
    }

    fn accounts(&mut self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let mut content = v_flex().gap_4().child(div().child(
            "Configure a GitHub username and organization. Authentication stays in GitHub CLI.",
        ));
        if self
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.accounts.is_empty())
        {
            content = content
                .child(div().child("Welcome to Buddy. Add your first account to get started."));
        }
        content = content
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .child("GitHub username")
                            .child(Input::new(&self.fields["username"]).disabled(self.busy)),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .child("Organization")
                            .child(Input::new(&self.fields["organization"]).disabled(self.busy)),
                    ),
            )
            .child(
                Button::new("add-account")
                    .label("Add account")
                    .disabled(self.busy || self.must_reload || self.snapshot.is_none())
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.backend(
                            BackendCommand::AddAccount {
                                username: this.value("username", cx),
                                org: this.value("organization", cx),
                                provider: None,
                            },
                            cx,
                        );
                    })),
            );
        for account_help::ProviderRow {
            record,
            key,
            provider,
            codex,
        } in self.provider_rows(cx)
        {
            let mut choices = h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child("Usage provider");
            for (value, label, slug) in [
                (UsageProvider::Copilot, "GitHub Copilot", "Copilot"),
                (UsageProvider::Codex, "ChatGPT / Codex", "Codex"),
            ] {
                let id = record.id.clone();
                let account_key = key.clone();
                let unavailable = value == UsageProvider::Codex && codex.disabled;
                choices = choices.child(
                    Button::new(format!("provider-{}-{slug}", record.id))
                        .label(label)
                        .selected(provider == value)
                        .disabled(self.busy || self.must_reload || unavailable)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // The durable local choice controls the incumbent fallback.
                            // Convex still owns the inline account provider.
                            let edit = LocalEdit::Provider {
                                account_key: account_key.clone(),
                                provider: value,
                            };
                            match Settings::try_update(cx, |config| edit.apply(config)) {
                                Ok(()) if this.snapshot.is_none() => { this.status = Some("Provider choice saved locally. Reload synced settings to update Convex.".into()); cx.notify(); },
                                Ok(()) => this.backend(
                                    BackendCommand::UpdateAccount {
                                        id: id.clone(),
                                        repo_root: None,
                                        provider: Some(value),
                                    },
                                    cx,
                                ),
                                Err(error) => {
                                    this.status = Some(error.to_string());
                                    cx.notify();
                                }
                            }
                        })),
                );
            }
            let choices = choices.child(
                div()
                    .debug_selector({
                        let id = record.id.clone();
                        move || format!("provider-hint-{id}")
                    })
                    .text_color(cx.theme().muted_foreground)
                    .child(codex.hint),
            );
            let repo_id = format!("repo-{}", record.id);
            let repo_field = self.fields[&repo_id].clone();
            let id = record.id.clone();
            let save_repo = Button::new(format!("save-{repo_id}"))
                .label("Save folder")
                .disabled(self.busy || self.must_reload || self.snapshot.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.backend(
                        BackendCommand::UpdateAccount {
                            id: id.clone(),
                            repo_root: Some(this.value(&repo_id, cx)),
                            provider: None,
                        },
                        cx,
                    );
                }));
            let browse_field = format!("repo-{}", record.id);
            let browse = Button::new(format!("browse-repo-{}", record.id))
                .label("Browse")
                .disabled(self.busy || self.snapshot.is_none())
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.choose_path(browse_field.clone(), true, cx)
                }));
            let id = record.id.clone();
            let confirming = self.confirm_remove.as_deref() == Some(&id);
            content = content.child(
                v_flex()
                    .gap_2()
                    .p_4()
                    .border_1()
                    .border_color(cx.theme().border)
                    .rounded_md()
                    .child(div().child(format!("{} / {}", record.org, record.username)))
                    .child(choices)
                    .child("Repository folder, leave empty to use the default")
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                Input::new(&repo_field)
                                    .flex_1()
                                    .disabled(self.busy || self.snapshot.is_none()),
                            )
                            .child(browse)
                            .child(save_repo),
                    )
                    .child(
                        Button::new(format!("remove-{}", record.id))
                            .label(if confirming {
                                "Confirm removal"
                            } else {
                                "Remove account"
                            })
                            .disabled(self.busy || self.must_reload || self.snapshot.is_none())
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if this.confirm_remove.as_deref() == Some(&id) {
                                    this.backend(
                                        BackendCommand::RemoveAccount { id: id.clone() },
                                        cx,
                                    );
                                } else {
                                    this.confirm_remove = Some(id.clone());
                                    cx.notify();
                                }
                            })),
                    ),
            );
        }
        content
            .child(self.field(
                "enterprise",
                "GitHub enterprise slug",
                |this, value, cx| this.local(LocalEdit::EnterpriseSlug(value), cx),
                cx,
            ))
            .child(account_help::authentication(cx))
    }

    fn pull_requests(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let pr = self
            .snapshot
            .as_ref()
            .map(|snapshot| snapshot.pr.clone())
            .unwrap_or_else(|| Settings::global(cx).config.pr.clone());
        let disabled = self.busy || self.must_reload || self.snapshot.is_none();
        v_flex()
            .gap_4()
            .child("Refresh interval in minutes")
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(REFRESH_MINUTES.into_iter().map(|minutes| {
                        Button::new(format!("pr-refresh-{minutes}"))
                            .label(minutes.to_string())
                            .selected(pr.refresh_interval == f64::from(minutes))
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.backend(
                                    BackendCommand::Preference(SyncedEdit::RefreshMinutes(minutes)),
                                    cx,
                                )
                            }))
                    })),
            )
            .child(
                Button::new("pr-auto-refresh")
                    .label(if pr.auto_refresh {
                        "Automatic refresh: on"
                    } else {
                        "Automatic refresh: off"
                    })
                    .selected(pr.auto_refresh)
                    .disabled(disabled)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.backend(
                            BackendCommand::Preference(SyncedEdit::AutoRefresh(!pr.auto_refresh)),
                            cx,
                        )
                    })),
            )
            .child("Recently merged pull requests, days")
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .children(RECENTLY_MERGED_DAYS.into_iter().map(|days| {
                        Button::new(format!("pr-days-{days}"))
                            .label(days.to_string())
                            .selected(pr.recently_merged_days == f64::from(days))
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.backend(
                                    BackendCommand::Preference(SyncedEdit::RecentlyMergedDays(
                                        days,
                                    )),
                                    cx,
                                )
                            }))
                    })),
            )
    }

    fn load_models(&mut self, force: bool, cx: &mut Context<Self>) {
        if self.busy || (!force && self.models_loading) {
            return;
        }
        if force {
            self.models_generation += 1;
        }
        let key = self.models_account_key(cx);
        self.models_requested_key = Some(key.clone());
        self.models_loading = true;
        self.models_error = None;
        let account = key.0;
        let selected = account.clone();
        let generation = self.models_generation;
        let cli_generation = self.cli_account_generation;
        self.run(
            cx,
            async move { buddy_core::copilot_models::list_with_account(&account).await },
            move |this, result, cx| {
                this.finish_models(generation, cli_generation, &selected, result, cx)
            },
        );
    }

    /// A model list arrived. It belongs to the account it was requested for:
    /// a later account choice, refresh, or save that changed the account drops
    /// it without clearing a newer request's loading indicator or touching
    /// unrelated panel save feedback.
    fn finish_models(
        &mut self,
        generation: u64,
        cli_generation: u64,
        selected: &str,
        result: Result<
            (String, Vec<buddy_core::copilot_models::Model>),
            buddy_core::copilot_models::ListError,
        >,
        cx: &mut Context<Self>,
    ) {
        if self.models_generation != generation || self.saved_copilot(cx).gh_account != selected {
            return;
        }
        self.models_loading = false;
        let can_sync_cli = selected.is_empty() && self.cli_account_generation == cli_generation;
        match result {
            Ok((resolved_account, models)) => {
                if selected.is_empty()
                    && !can_sync_cli
                    && self
                        .active_cli_account
                        .as_deref()
                        .is_none_or(|active| !active.eq_ignore_ascii_case(&resolved_account))
                {
                    // A newer CLI login probe resolved a different account (or
                    // signed out); drop this stale catalog and reload if needed.
                    self.forget_models();
                    if self.active_cli_account.is_some() {
                        self.maybe_auto_load_models(cx);
                    }
                    return;
                }
                if can_sync_cli {
                    self.cli_account_generation = self.cli_account_generation.wrapping_add(1);
                    self.active_cli_account = Some(resolved_account.clone());
                    self.models_requested_key =
                        Some((String::new(), Some(resolved_account.clone())));
                }
                self.models_error = None;
                self.models_status = Some(format!(
                    "{} models available for this account",
                    models.len()
                ));
                self.models = models;
                self.models_account = selected.to_string();
                self.models_resolved_cli_account = selected.is_empty().then_some(resolved_account);
                self.refresh_disabled_model_warning(cx);
                self.pending_model_selects = true;
            }
            Err(error) => {
                if selected.is_empty()
                    && !can_sync_cli
                    && self.active_cli_account.as_deref().is_some_and(|active| {
                        error
                            .resolved_account
                            .as_deref()
                            .is_none_or(|resolved| !active.eq_ignore_ascii_case(resolved))
                    })
                {
                    self.forget_models();
                    self.maybe_auto_load_models(cx);
                    return;
                }
                if can_sync_cli {
                    self.cli_account_generation = self.cli_account_generation.wrapping_add(1);
                    self.active_cli_account = error.resolved_account;
                    self.models_requested_key =
                        Some((String::new(), self.active_cli_account.clone()));
                }
                self.models.clear();
                self.models_account.clear();
                self.models_resolved_cli_account = None;
                self.models_status = None;
                self.models_error = Some(error.message.into());
                self.pending_model_selects = true;
            }
        }
    }

    /// The loaded models, unless the saved account has changed since, for
    /// example through Reload synced settings: those belong to another account.
    fn current_models(&self, cx: &App) -> &[buddy_core::copilot_models::Model] {
        if self.models_account == self.saved_copilot(cx).gh_account {
            &self.models
        } else {
            &[]
        }
    }

    fn notifications(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        crate::settings::sound_diagnostic::record(
            "panel-render",
            Settings::global(cx)
                .config
                .notifications
                .play_sound_on_review_complete,
            None,
            None,
        );
        let enabled = Settings::global(cx)
            .config
            .notifications
            .play_sound_on_review_complete;
        crate::settings::sound_probe::observe(
            "notifications",
            v_flex()
                .when(crate::settings::sound_diagnostic::enabled(), |surface| {
                    surface
                        .capture_any_mouse_down(|event, _, cx| {
                            crate::settings::sound_diagnostic::mouse(
                                "mouse-down-capture",
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                Settings::global(cx)
                                    .config
                                    .notifications
                                    .play_sound_on_review_complete,
                            );
                        })
                        .capture_any_mouse_up(|event, _, cx| {
                            crate::settings::sound_diagnostic::mouse(
                                "mouse-up-capture",
                                f32::from(event.position.x),
                                f32::from(event.position.y),
                                Settings::global(cx)
                                    .config
                                    .notifications
                                    .play_sound_on_review_complete,
                            );
                        })
                })
                .gap_4()
                .child(crate::settings::sound_probe::observe(
                    "sound-button",
                    Button::new("review-sound-enabled")
                        .label(if enabled {
                            "Review completion sound: on"
                        } else {
                            "Review completion sound: off"
                        })
                        .selected(enabled)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            crate::settings::sound_diagnostic::record(
                                "callback",
                                Settings::global(cx)
                                    .config
                                    .notifications
                                    .play_sound_on_review_complete,
                                Some(!enabled),
                                None,
                            );
                            this.local(LocalEdit::NotificationEnabled(!enabled), cx)
                        })),
                ))
                .child(self.field(
                    "sound",
                    "Notification audio file",
                    |this, value, cx| this.save_sound(value, cx),
                    cx,
                ))
                .child("MP3, WAV, OGG, FLAC, AAC, or M4A. Maximum 5 MiB.")
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("choose-sound")
                                .label("Choose audio file")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.choose_sound_file(cx))),
                        )
                        .child(
                            Button::new("preview-sound")
                                .label(if self.preview_playing {
                                    "Playing…"
                                } else {
                                    "Preview"
                                })
                                .disabled(self.busy || self.preview_playing)
                                .on_click(cx.listener(|this, _, _, cx| this.preview_sound(cx))),
                        )
                        .child(
                            Button::new("stop-sound")
                                .label("Stop")
                                .disabled(!self.preview_playing)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.stop_preview();
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("clear-sound")
                                .label("Clear sound")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.stop_preview();
                                    this.local(LocalEdit::NotificationSound(String::new()), cx);
                                    this.pending_fields.push(("sound".into(), String::new()));
                                })),
                        ),
                ),
        )
    }

    fn load_key_status(&mut self, cx: &mut Context<Self>) {
        let Ok(path) = buddy_core::config::config_path() else {
            return;
        };
        self.key_generation = self.key_generation.wrapping_add(1);
        let generation = self.key_generation;
        self.run(
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    buddy_core::pollen_credentials::load_at(&path).map(|key| key.is_some())
                })
                .await
            },
            move |this, result, _| {
                if this.key_generation != generation {
                    return;
                }
                match result {
                    Ok(Ok(configured)) => this.pollen_configured = Some(configured),
                    _ => this.status = Some(
                        "Secure storage is unavailable. Unlock your OS credential store and retry."
                            .into(),
                    ),
                }
            },
        );
    }

    fn save_key(&mut self, value: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Ok(path) = buddy_core::config::config_path() else {
            self.status = Some("Configuration path is unavailable.".into());
            return;
        };
        self.busy = true;
        self.key_generation = self.key_generation.wrapping_add(1);
        let generation = self.key_generation;
        let configured = !value.trim().is_empty();
        self.run(
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    buddy_core::pollen_credentials::save_at(&path, &value)
                })
                .await
            },
            move |this, result, _| {
                if this.key_generation != generation {
                    return;
                }
                this.busy = false;
                this.status = Some(match result {
                    Ok(Ok(())) => {
                        this.pollen_configured = Some(configured);
                        this.pending_key_clear = true;
                        "Saved securely".into()
                    }
                    Ok(Err(error)) => error.to_string(),
                    Err(_) => {
                        "Secure storage could not finish saving. Retry after unlocking it.".into()
                    }
                });
            },
        );
    }

    fn weather(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        v_flex().gap_4().child("Google Pollen API key")
            .child(match self.pollen_configured { Some(true) => "A key is configured in OS credential storage.", Some(false) => "No key is configured.", None => "Secure storage has not confirmed a key. Check secure storage to retry." })
            .child(self.field("pollen", "New API key", |this, value, cx| this.save_key(value, cx), cx))
            .child(h_flex().gap_2().child(Button::new("clear-pollen-key").label("Clear saved key").disabled(self.busy).on_click(cx.listener(|this, _, _, cx| this.save_key(String::new(), cx))))
                .child(Button::new("reload-pollen-status").label("Check secure storage").disabled(self.busy).on_click(cx.listener(|this, _, _, cx| this.load_key_status(cx)))))
            .child(Button::new("pollen-api-setup").label("Enable the Google Pollen API").on_click(|_, _, cx| cx.open_url("https://console.cloud.google.com/apis/library/pollen.googleapis.com")))
            .child(div().text_color(cx.theme().muted_foreground).child("Saved keys remain in the OS credential store. Buddy never fills them into this form. Your weather location is selected on the dashboard."))
    }

    pub fn deactivate(&mut self) {
        self.stop_preview();
    }

    pub(crate) fn sidebar(&self, cx: &mut Context<Self>) -> gpui_kit::AnyElement {
        use crate::shell::sidebar;
        sidebar::panel("Settings", cx)
            .child(
                sidebar::tree()
                    .child(sidebar::group(IconName::FolderOpen, "Settings", cx))
                    .children(PANELS.into_iter().map(|(panel, label)| {
                        sidebar::row(
                            format!("settings-panel-{label}"),
                            IconName::FileText,
                            label,
                            self.panel == panel,
                            false,
                            cx,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| this.open_panel(panel, cx)))
                    })),
            )
            .into_any_element()
    }

    fn open_panel(&mut self, panel: Panel, cx: &mut Context<Self>) {
        (self.on_category_open)(cx);
        self.select_panel(panel);
        if panel == Panel::Advanced {
            self.refresh_cache_stats(cx);
        } else if panel == Panel::Copilot {
            if self.saved_copilot(cx).gh_account.is_empty() && cx.has_global::<Runtime>() {
                self.detect_active_account(cx);
            }
            self.maybe_auto_load_models(cx);
        }
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn seed_other_panel(&mut self, cx: &mut Context<Self>) {
        self.select_panel(Panel::Notifications);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn showing_accounts(&self) -> bool {
        self.panel == Panel::Accounts
    }

    /// `settings-accounts`: the Accounts panel, from the status bar's account
    /// and the dashboard's Settings and Configure Accounts actions.
    pub(crate) fn show_accounts(&mut self, cx: &mut Context<Self>) {
        self.select_panel(Panel::Accounts);
        cx.notify();
    }

    fn select_panel(&mut self, panel: Panel) {
        if self.panel != panel {
            self.stop_preview();
            self.status = None;
        }
        self.panel = panel;
        self.confirm_remove = None;
        self.confirm_reset = false;
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.install_pending(window, cx);
        if !self.started && cx.has_global::<Runtime>() {
            self.started = true;
            self.load_backend(cx);
            self.load_key_status(cx);
            self.detect_active_account(cx);
        }
        if self.panel == Panel::Copilot {
            self.maybe_auto_load_models(cx);
        }
        let panel = match self.panel {
            Panel::Accounts => self.accounts(cx).into_any_element(),
            Panel::Appearance => self.appearance(cx).into_any_element(),
            Panel::PullRequests => self.pull_requests(cx).into_any_element(),
            Panel::Copilot => self.copilot(cx).into_any_element(),
            Panel::Notifications => self.notifications(cx).into_any_element(),
            Panel::Weather => self.weather(cx).into_any_element(),
            Panel::Advanced => self.advanced(cx).into_any_element(),
        };
        let reloaded = self.status.as_deref() == Some("Settings reloaded");
        crate::settings::sound_probe::observe(
            "settings-root",
            v_flex()
                .id("application-settings")
                .size_full()
                .min_h_0()
                .gap_2()
                .px(zpx(30.))
                .py(zpx(24.))
                .text_color(cx.theme().foreground)
                .child(
                    h_flex()
                        .gap_4()
                        .justify_between()
                        .child(
                            div()
                                .text_size(zpx(24.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(crate::theme::BuddyPalette::global(cx).text_heading)
                                .child(PANELS.iter().find(|(p, _)| *p == self.panel).unwrap().1),
                        )
                        .child(div().flex_1())
                        .children(reloaded.then(|| {
                            div()
                                .text_size(zpx(11.))
                                .text_color(cx.theme().muted_foreground)
                                .child("Settings reloaded")
                        }))
                        .child(
                            Button::new("reload-synced-settings")
                                .ghost()
                                .small()
                                .label("Reload synced settings")
                                .disabled(self.busy)
                                .on_click(cx.listener(|this, _, _, cx| this.load_backend(cx))),
                        ),
                )
                .when(!self.shell_navigation, |this| {
                    this.child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .children(PANELS.into_iter().map(|(panel, label)| {
                                Button::new(format!("settings-panel-{label}"))
                                    .label(label)
                                    .selected(self.panel == panel)
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| {
                                            this.open_panel(panel, cx)
                                        }),
                                    )
                            })),
                    )
                })
                .children(
                    self.backend_warning
                        .clone()
                        .map(|warning| div().child(warning)),
                )
                .children(
                    self.status
                        .clone()
                        .filter(|status| !reloaded && Some(status) != self.backend_warning.as_ref())
                        .map(|status| div().child(status)),
                )
                .child(
                    v_flex()
                        .id("settings-panel-content")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .gap_4()
                        .child(panel),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui_kit::test]
    fn activation_refreshes_clean_fields_and_themes_preserve_unrelated_drafts(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = SettingsView::new(window, cx);
                        view.fields["font"]
                            .update(cx, |input, cx| input.set_value("Unsaved font", window, cx));
                        view.fields["enterprise"].update(cx, |input, cx| {
                            input.set_value("unsaved-enterprise", window, cx)
                        });
                        view.fields["sound"]
                            .update(cx, |input, cx| input.set_value("unsaved.wav", window, cx));
                        // Picker results remain drafts; acknowledged saves become
                        // clean and must follow subsequent external edits.
                        view.pending_fields
                            .push(("sound".into(), "unsaved.wav".into()));
                        view.queue_saved_field("mono-font", "Previously saved mono".into());
                        view.install_pending(window, cx);
                        let mut external = Settings::global(cx).config.clone();
                        external.ui.accent_color = "#123456".into();
                        external.ui.font_family = "External font".into();
                        external.ui.mono_font_family = "External mono".into();
                        external.copilot.model = "external-model".into();
                        Settings::replace(cx, external);
                        view.activate(cx);
                        view.install_pending(window, cx);
                        assert_eq!(view.value("accent", cx), "#123456");
                        assert_eq!(view.value("mono-font", cx), "External mono");
                        assert_eq!(view.value("model", cx), "external-model");
                        assert_eq!(view.value("font", cx), "Unsaved font");
                        assert_eq!(view.value("enterprise", cx), "unsaved-enterprise");
                        assert_eq!(view.value("sound", cx), "unsaved.wav");
                        let mut changed = Settings::global(cx).config.clone();
                        LocalEdit::Theme(ThemeName::Light)
                            .apply(&mut changed)
                            .unwrap();
                        Settings::replace(cx, changed);
                        view.queue_color_fields(cx);
                        view.install_pending(window, cx);
                        assert_eq!(view.value("accent", cx), "#0078d4");
                        assert_eq!(view.value("font", cx), "Unsaved font");
                        assert_eq!(view.value("enterprise", cx), "unsaved-enterprise");
                        assert_eq!(view.value("sound", cx), "unsaved.wav");
                        let mut external = Settings::global(cx).config.clone();
                        external.ui.accent_color = "#fedcba".into();
                        Settings::replace(cx, external);
                        view.activate(cx);
                        view.install_pending(window, cx);
                        assert_eq!(view.value("accent", cx), "#fedcba");
                        view
                    })
                })
            }))
            .unwrap();
    }

    #[gpui_kit::test]
    fn first_run_opens_accounts_and_never_prefills_a_legacy_secret(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let mut config = buddy_core::config::AppConfig::default();
                config.ui.pollen_api_key = "fixture-secret-must-remain-out-of-the-form".into();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = SettingsView::new(window, cx);
                        assert!(view.panel == Panel::Accounts);
                        assert!(view.value("pollen", cx).is_empty());
                        assert!(!view.started);
                        view.panel = Panel::Notifications;
                        view.status = Some("Choose an absolute audio file.".into());
                        view.backend_warning = Some(BackendError::UnknownSaveResult.to_string());
                        view.must_reload = true;
                        view.confirm_reset = true;
                        view.select_panel(Panel::Weather);
                        assert!(view.status.is_none());
                        assert!(!view.confirm_reset);
                        assert!(view.must_reload);
                        assert_eq!(
                            view.backend_warning.as_deref(),
                            Some(BackendError::UnknownSaveResult.to_string()).as_deref()
                        );
                        view.select_panel(Panel::Advanced);
                        assert!(view.status.is_none());
                        assert!(view.backend_warning.is_some());
                        view
                    })
                })
            }))
            .unwrap();
    }
}

impl SettingsView {
    pub(crate) fn destination(
        &self,
        entity: gpui_kit::Entity<Self>,
        cx: &gpui_kit::App,
    ) -> crate::shell::navigation::Destination {
        let panel = self.panel;
        let _ = cx;
        crate::shell::navigation::Destination {
            key: format!("settings:{}", panel as usize),
            label: PANELS.iter().find(|(p, _)| *p == panel).unwrap().1.into(),
            section: Some(crate::app::Section::Settings),
            badge: None,
            available: std::rc::Rc::new(|_| true),
            close: std::rc::Rc::new(|_| {}),
            restore: std::rc::Rc::new(move |window, cx| {
                let _ = window;
                entity.update(cx, |view, cx| {
                    view.select_panel(panel);
                    if panel == Panel::Copilot
                        && view.saved_copilot(cx).gh_account.is_empty()
                        && cx.has_global::<Runtime>()
                    {
                        view.detect_active_account(cx);
                    }
                    cx.notify();
                });
            }),
        }
    }
}

#[cfg(test)]
mod global_tab_tests {
    use super::*;
    #[gpui_kit::test]
    fn selecting_a_global_tab_restores_the_panel_and_keeps_unsaved_fields(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        cx.foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(Settings::new(config));
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    let view = cx.new(|cx| SettingsView::new(window, cx));
                    let accounts = view.read(cx).destination(view.clone(), cx);
                    view.update(cx, |view, cx| {
                        view.select_panel(Panel::Appearance);
                        view.fields
                            .get("font")
                            .unwrap()
                            .update(cx, |input, cx| input.set_value("Unsaved font", window, cx));
                    });
                    let appearance = view.read(cx).destination(view.clone(), cx);
                    assert_ne!(accounts.key, appearance.key);
                    (accounts.restore)(window, cx);
                    assert!(view.read(cx).panel == Panel::Accounts);
                    (appearance.restore)(window, cx);
                    assert!(view.read(cx).panel == Panel::Appearance);
                    assert_eq!(view.read(cx).value("font", cx), "Unsaved font");
                    view
                })
            }))
            .unwrap();
    }
}
