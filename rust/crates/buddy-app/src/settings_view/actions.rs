//! File, audio, and advanced settings actions.
use super::*;
use crate::notification_audio;
use gpui_kit::PathPromptOptions;

pub(super) fn local_field_values(
    config: &buddy_core::config::AppConfig,
) -> [(&'static str, &String); 10] {
    [
        ("accent", &config.ui.accent_color),
        ("text", &config.ui.font_color),
        ("background", &config.ui.bg_primary),
        ("secondary", &config.ui.bg_secondary),
        ("status-background", &config.ui.status_bar_bg),
        ("status-text", &config.ui.status_bar_fg),
        ("font", &config.ui.font_family),
        ("mono-font", &config.ui.mono_font_family),
        ("enterprise", &config.ui.enterprise_slug),
        ("sound", &config.notifications.review_complete_sound_path),
    ]
}

/// The Advanced pane's status after Clear cached data.
pub(super) fn cache_cleared_status(result: Result<(), String>) -> String {
    match result {
        Ok(()) => "Native cached data cleared. It reloads when the dashboard opens.".into(),
        Err(error) => format!(
            "Native cached data was cleared from memory, but not from disk. {error} Cached entries will not be restored again this session."
        ),
    }
}

impl SettingsView {
    pub(super) fn refresh_cache_stats(&mut self, cx: &App) {
        self.cache_stats = crate::data_cache::storage_stats(cx);
    }

    /// Show the outcome of Clear cached data (the app runs it on the views).
    pub(crate) fn cache_cleared(&mut self, result: Result<(), String>, cx: &mut Context<Self>) {
        self.refresh_cache_stats(cx);
        self.status = Some(cache_cleared_status(result));
        cx.notify();
    }

    pub(super) fn queue_saved_field(&mut self, id: &str, value: String) {
        self.field_baselines.insert(id.into(), value.clone());
        self.pending_fields.push((id.into(), value));
    }

    pub(super) fn queue_local_fields(&mut self, cx: &App) {
        let config = &Settings::global(cx).config;
        for (id, value) in local_field_values(config) {
            self.queue_saved_field(id, value.clone());
        }
    }

    pub(super) fn queue_color_fields(&mut self, cx: &App) {
        for (id, value) in local_field_values(&Settings::global(cx).config)
            .into_iter()
            .take(6)
        {
            self.queue_saved_field(id, value.clone());
        }
    }

    fn queue_reset_fields(&mut self, cx: &App) {
        for (id, value) in local_field_values(&Settings::global(cx).config)
            .into_iter()
            .filter(|(id, _)| *id != "enterprise")
        {
            self.queue_saved_field(id, value.clone());
        }
    }

    /// Preserve real drafts while refreshing unchanged fields on re-entry.
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        let config = &Settings::global(cx).config;
        for (id, value) in local_field_values(config).into_iter().chain([
            ("model", &config.copilot.model),
            ("premium-model", &config.copilot.premium_model),
        ]) {
            if self
                .field_baselines
                .get(id)
                .is_some_and(|baseline| self.value(id, cx) == *baseline)
                && !self.pending_fields.iter().any(|(key, _)| key == id)
            {
                self.queue_saved_field(id, value.clone());
                if matches!(id, "model" | "premium-model") {
                    self.pending_model_selects = true;
                }
            }
        }
        self.refresh_cache_stats(cx);
        if self.panel == Panel::Copilot
            && self.saved_copilot(cx).gh_account.is_empty()
            && cx.has_global::<Runtime>()
        {
            self.detect_active_account(cx);
        }
        cx.notify();
    }
    /// Opens an OS file chooser filtered to supported audio extensions and
    /// validates + persists the selected file immediately without a second Save click.
    pub(super) fn choose_sound_file(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let origin = self.panel;
        let rx = super::audio_dialog::prompt_audio_file(cx);
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                let current_feedback = this.status.clone();
                match result {
                    Ok(Ok(Some(path))) => {
                        this.apply_chosen_sound_path(path, cx);
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        this.status = Some(
                            "The file chooser could not open. Enter an absolute path instead."
                                .into(),
                        );
                    }
                }
                if this.panel != origin {
                    this.status = current_feedback;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn apply_chosen_sound_path(
        &mut self,
        path: std::path::PathBuf,
        cx: &mut Context<Self>,
    ) {
        let display = path.display().to_string();
        self.stop_preview();
        self.pending_fields.push(("sound".into(), display.clone()));
        if self.busy {
            self.pending_sound_save = Some(display);
            self.status =
                Some("Audio file selected. Saving once the current operation finishes…".into());
            cx.notify();
        } else {
            self.save_sound(display, cx);
        }
    }

    pub(super) fn choose_path(&mut self, field: String, directories: bool, cx: &mut Context<Self>) {
        let origin = self.panel;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: !directories,
            directories,
            multiple: false,
            prompt: Some(
                if directories {
                    "Choose repository folder"
                } else {
                    "Choose audio file"
                }
                .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                let current_feedback = this.status.clone();
                match result {
                    Ok(Ok(Some(paths))) => {
                        if let Some(path) = paths.into_iter().next() {
                            if field == "sound" {
                                this.stop_preview();
                            }
                            this.pending_fields
                                .push((field, path.display().to_string()));
                            this.status = Some("File selected. Save to apply the change.".into());
                        }
                    }
                    Ok(Ok(None)) => {}
                    _ => {
                        this.status = Some(
                            "The file chooser could not open. Enter an absolute path instead."
                                .into(),
                        )
                    }
                }
                if this.panel != origin {
                    this.status = current_feedback;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn save_sound(&mut self, value: String, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.pending_sound_save = None;
        self.stop_preview();
        self.busy = true;
        let path = value.trim().to_string();
        self.run(
            cx,
            async move {
                tokio::task::spawn_blocking(move || {
                    notification_audio::validate(&path).map(|()| path)
                })
                .await
            },
            |this, result, cx| {
                this.busy = false;
                match result {
                    Ok(Ok(path)) => this.local(LocalEdit::NotificationSound(path), cx),
                    Ok(Err(error)) => this.status = Some(error.into()),
                    Err(_) => {
                        this.status =
                            Some("The audio file could not be checked. Try another file.".into())
                    }
                }
            },
        );
    }

    pub(super) fn stop_preview(&mut self) {
        if self.preview_playing {
            self.status = Some("Preview stopped".into());
        }
        self.preview_generation = self.preview_generation.wrapping_add(1);
        self.preview.stop();
        self.preview_playing = false;
    }

    pub(super) fn preview_sound(&mut self, cx: &mut Context<Self>) {
        self.stop_preview();
        let generation = self.preview_generation;
        let path = self.value("sound", cx);
        let rx = self.preview.start(path);
        self.preview_playing = true;
        self.status = Some("Playing a preview, up to 30 seconds.".into());
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                if this.preview_generation != generation {
                    return;
                }
                this.preview_playing = false;
                this.status = Some(match result {
                    Ok(Ok(())) => "Preview finished".into(),
                    Ok(Err(error)) => error.into(),
                    Err(_) => "The audio preview could not finish.".into(),
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn reset_preferences(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if !self.confirm_reset {
            self.confirm_reset = true;
            cx.notify();
            return;
        }
        self.stop_preview();
        self.busy = true;
        self.key_generation = self.key_generation.wrapping_add(1);
        let Ok(path) = buddy_core::config::config_path() else {
            self.busy = false;
            self.status = Some("Configuration path is unavailable.".into());
            return;
        };
        self.run(cx, async move { tokio::task::spawn_blocking(move || buddy_core::pollen_credentials::save_at(&path, "")).await }, |this, result, cx| {
            this.busy = false; this.confirm_reset = false;
            match result {
                Ok(Ok(())) => {
                    this.pollen_configured = Some(false); this.pending_key_clear = true;
                    this.status = Some(match Settings::try_update(cx, |config| {
                        buddy_core::application_settings::reset_local_preferences(config);
                        Ok(())
                    }) { Ok(()) => { this.queue_reset_fields(cx); "Local preferences reset. Synced accounts, PR and Copilot settings, and the saved weather city are retained.".into() }, Err(error) => format!("Pollen key cleared. Local preferences were not reset: {error}") });
                }
                _ => this.status = Some("Secure storage could not clear the key. Local preferences were not reset. Unlock it and retry.".into()),
            }
        });
    }

    pub(super) fn advanced(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        v_flex().gap_4().child("Configuration file")
            .child(buddy_core::config::config_path().map(|path| path.display().to_string()).unwrap_or_else(|_| "Unavailable".into()))
            .child(Button::new("open-config-file").label("Open configuration").on_click(cx.listener(|_, _, _, cx| { if let Ok(path) = buddy_core::config::config_path() { cx.open_with_system(&path); } })))
            .child(Button::new("reload-configuration").label("Reload local configuration").on_click(cx.listener(|this, _, _, cx| {
                this.status = Some(match buddy_core::config::AppConfig::load() {
                    Ok(config) => { crate::theme::install(&config, cx); Settings::replace(cx, config); this.queue_local_fields(cx); cx.refresh_windows(); "Local configuration reloaded".into() }
                    Err(_) => "The configuration could not be read. Check the file and permissions.".into(),
                }); cx.notify();
            })))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Cached Data"),
                    )
                    .child(div().child(
                        "Buddy keeps a bounded local cache for faster startup and navigation. Clearing it leaves settings, credentials, and Convex records intact.",
                    ))
                    .child(
                        div()
                            .debug_selector(|| "settings-cache-stats".into())
                            .px_3()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(cx.theme().border)
                            .bg(cx.theme().secondary)
                            .child(self.cache_stats.label()),
                    )
                    .child(
                        Button::new("clear-native-cache")
                            .label("Clear cached data")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(SettingsEvent::ClearCache))),
                    ),
            )
            .child(div().child("Reset local appearance, dashboard visibility, provider overrides, notifications, and the pollen key. Synced accounts, PR/Copilot preferences, and your saved weather city are retained."))
            .child(Button::new("reset-local-preferences").label(if self.confirm_reset { "Confirm reset local preferences" } else { "Reset local preferences" }).disabled(self.busy).on_click(cx.listener(|this, _, _, cx| this.reset_preferences(cx))))
            .children(self.confirm_reset.then(|| Button::new("cancel-local-reset").label("Cancel reset").on_click(cx.listener(|this, _, _, cx| { this.confirm_reset = false; cx.notify(); }))))
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;

    #[test]
    fn a_failed_cache_deletion_is_reported_not_called_cleared() {
        assert_eq!(
            super::cache_cleared_status(Ok(())),
            "Native cached data cleared. It reloads when the dashboard opens."
        );
        let failed = super::cache_cleared_status(Err(
            "The saved Finance quotes could not be deleted (permission denied).".into(),
        ));
        assert!(
            failed.starts_with("Native cached data was cleared from memory, but not from disk.")
        );
        assert!(failed.contains("could not be deleted (permission denied)."));
        assert!(!failed.contains("Native cached data cleared."));
    }

    #[gpui_kit::test]
    fn advanced_panel_reports_cached_entries_and_updates_on_clear(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let data_path = dir.path().join(buddy_core::data_cache::FILE_NAME);
        let finance_path = dir.path().join(buddy_core::finance::cache::FILE_NAME);
        let now_ms = jiff::Timestamp::now().as_millisecond();
        let cache = Arc::new(buddy_core::data_cache::DataCache::open(
            Some(data_path.clone()),
            now_ms,
        ));
        let generation = cache.clear_generation();
        cache
            .put(
                generation,
                "dashboard:active-prs:test",
                &serde_json::json!({"total": 3}),
                now_ms,
            )
            .unwrap()
            .commit()
            .unwrap();
        buddy_core::finance::cache::save(
            &finance_path,
            &["AAPL".into()],
            &[buddy_core::finance::QuoteData {
                symbol: "AAPL".into(),
                name: "Apple".into(),
                price: 200.0,
                change: 1.0,
                change_percent: 0.5,
                previous_close: 199.0,
                market_open: true,
            }],
            now_ms,
        )
        .unwrap();

        let (window, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                gpui_kit::init(cx);
                let config = buddy_core::config::AppConfig::default();
                crate::theme::install(&config, cx);
                cx.set_global(super::Settings::new(config));
                crate::data_cache::install_for_test(
                    cache.clone(),
                    Some(finance_path.clone()),
                    buddy_core::github::GitHubClients::default(),
                    cx,
                );
                gpui_kit::open_window(Default::default(), cx, |window, cx| {
                    cx.new(|cx| {
                        let mut view = super::SettingsView::new(window, cx);
                        view.select_panel(super::Panel::Advanced);
                        view
                    })
                })
            }))
            .unwrap();
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        visual.run_until_parked();
        assert!(visual.debug_bounds("settings-cache-stats").is_some());
        view.read_with(&visual, |view, _| {
            assert_eq!(view.cache_stats.entry_count, 2);
            assert!(view.cache_stats.total_bytes > 0);
        });

        cache.clear().unwrap();
        buddy_core::finance::cache::Writer::shared(&finance_path)
            .clear(&finance_path)
            .unwrap();
        view.update(&mut visual, |view, cx| {
            view.cache_cleared(Ok(()), cx);
        });
        view.read_with(&visual, |view, _| {
            assert_eq!(view.cache_stats.entry_count, 0);
            assert_eq!(view.cache_stats.total_bytes, 0);
            assert_eq!(view.cache_stats.label(), "0 entries · 0 B");
        });
    }
}
