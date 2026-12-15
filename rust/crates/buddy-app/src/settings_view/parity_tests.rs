//! Electron parity for the Accounts guidance and the Copilot SDK panel.
use super::account_help::{AUTH_STEPS, CodexChoice, codex_choice, codex_owner};
use super::copilot::{
    AccountChoice, NO_ACCOUNTS_WARNING, account_choices, model_choices_for, summary_account,
    unique_usernames,
};
use super::*;
use buddy_core::config::{AppConfig, GitHubAccount};
use gpui_kit::{Bounds, Point, VisualTestContext, WindowBounds, WindowOptions, px, size};

fn account(username: &str, org: &str, provider: Option<UsageProvider>) -> GitHubAccount {
    GitHubAccount {
        username: username.into(),
        org: org.into(),
        repo_root: None,
        usage_provider: provider,
        extra: Default::default(),
    }
}

/// A rendered settings window without a Tokio runtime: the backend, key and
/// active-account loads never start, so only the cached config is shown.
fn open(
    cx: &mut gpui_kit::TestAppContext,
    config: AppConfig,
    panel: Panel,
) -> (VisualTestContext, Entity<SettingsView>) {
    let (window, view) = cx
        .foreground_executor()
        .clone()
        .block_test(cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::install(&config, cx);
            cx.set_global(Settings::new(config));
            gpui_kit::open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds {
                        origin: Point::default(),
                        size: size(px(1200.), px(820.)),
                    })),
                    ..Default::default()
                },
                cx,
                move |window, cx| {
                    cx.new(|cx| {
                        let mut settings = SettingsView::new(window, cx);
                        settings.select_panel(panel);
                        settings
                    })
                },
            )
        }))
        .unwrap();
    let visual = VisualTestContext::from_window(window, cx);
    visual.run_until_parked();
    (visual, view)
}

#[test]
fn the_account_picker_lists_each_configured_user_once_after_the_active_account() {
    let usernames = unique_usernames(["octo", "hubot", "octo"]);
    assert_eq!(usernames, ["octo", "hubot"]);
    let labels = |choices: Vec<AccountChoice>| {
        choices
            .into_iter()
            .map(|choice| (choice.label, choice.selected))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(account_choices("", &usernames, None)),
        [
            ("Use active CLI account".into(), true),
            ("octo".into(), false),
            ("hubot".into(), false),
        ]
    );
    assert_eq!(
        labels(account_choices("hubot", &usernames, Some("octo"))),
        [
            ("Use active CLI account (octo)".into(), false),
            ("octo".into(), false),
            ("hubot".into(), true),
        ]
    );
    // A saved account that was later removed stays visible and selected.
    let stale = account_choices("removed-user", &usernames, None);
    assert_eq!(stale.len(), 4);
    assert_eq!(
        stale.last(),
        Some(&AccountChoice {
            value: "removed-user".into(),
            label: "removed-user".into(),
            selected: true,
        })
    );
    assert_eq!(
        account_choices("", &[], None)
            .into_iter()
            .map(|choice| choice.value)
            .collect::<Vec<_>>(),
        [String::new()]
    );
}

#[test]
fn the_summary_names_the_active_cli_account_when_none_is_saved() {
    assert_eq!(summary_account(""), "Active CLI account");
    assert_eq!(summary_account("octo"), "octo");
}

#[test]
fn only_the_codex_owner_and_copilot_accounts_may_choose_codex() {
    let rows = [
        ("team/one", "one", UsageProvider::Copilot),
        ("team/two", "two", UsageProvider::Codex),
        ("team/three", "three", UsageProvider::Codex),
    ];
    let owner = codex_owner(rows);
    assert_eq!(owner, Some(("team/two", "two")));
    assert_eq!(
        codex_choice(owner, "team/one", true),
        CodexChoice {
            disabled: true,
            hint: "The local Codex login is already assigned to two.".into(),
        }
    );
    assert_eq!(
        codex_choice(owner, "team/two", true),
        CodexChoice {
            disabled: false,
            hint: "This selection syncs through Convex.".into(),
        }
    );
    assert_eq!(
        codex_choice(None, "team/one", false),
        CodexChoice {
            disabled: false,
            hint: "This selection is saved locally on this device.".into(),
        }
    );
    assert_eq!(
        codex_owner([("team/one", "one", UsageProvider::Copilot)]),
        None
    );
}

#[test]
fn the_authentication_help_keeps_electrons_three_commands() {
    assert_eq!(
        AUTH_STEPS,
        [
            ("Install GitHub CLI:", "winget install GitHub.cli"),
            ("Login:", "gh auth login"),
            ("Verify:", "gh auth status"),
        ]
    );
}

#[gpui_kit::test]
fn the_accounts_panel_disables_codex_for_other_accounts_and_shows_sign_in_help(
    cx: &mut gpui_kit::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.github.accounts = vec![
        account("one", "team", None),
        account("two", "team", Some(UsageProvider::Codex)),
    ];
    // A durable local choice is the effective provider, as the buttons show.
    config
        .github
        .usage_provider_overrides
        .insert("team/one".into(), UsageProvider::Codex);
    let (mut visual, view) = open(cx, config, Panel::Accounts);
    let rows = view.read_with(&visual, |view, cx| {
        view.provider_rows(cx)
            .into_iter()
            .map(|row| (row.record.username, row.provider, row.codex))
            .collect::<Vec<_>>()
    });
    assert_eq!(
        rows,
        [
            (
                "one".to_string(),
                UsageProvider::Codex,
                CodexChoice {
                    disabled: false,
                    hint: "This selection is saved locally on this device.".into(),
                }
            ),
            (
                "two".to_string(),
                UsageProvider::Codex,
                CodexChoice {
                    disabled: true,
                    hint: "The local Codex login is already assigned to one.".into(),
                }
            ),
        ]
    );
    assert!(
        visual
            .debug_bounds("accounts-authentication-help")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("provider-hint-local-team/two")
            .is_some()
    );
}

#[gpui_kit::test]
fn the_copilot_panel_summarizes_saved_settings_and_offers_configured_accounts(
    cx: &mut gpui_kit::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.github.accounts = vec![
        account("one", "team", None),
        account("one", "other-team", None),
        account("two", "team", None),
    ];
    config.copilot.gh_account = "two".into();
    config.copilot.model = "fixture-model".into();
    let (mut visual, view) = open(cx, config, Panel::Copilot);
    view.read_with(&visual, |view, cx| {
        assert_eq!(view.configured_usernames(cx), ["one", "two"]);
        let saved = view.saved_copilot(cx);
        assert_eq!(saved.gh_account, "two");
        assert_eq!(saved.model, "fixture-model");
    });
    assert!(visual.debug_bounds("copilot-account-picker").is_some());
    assert!(visual.debug_bounds("copilot-config-summary").is_some());
    assert!(visual.debug_bounds("copilot-no-accounts-warning").is_none());
}

#[gpui_kit::test]
fn the_copilot_panel_warns_when_no_accounts_are_configured(cx: &mut gpui_kit::TestAppContext) {
    let (mut visual, view) = open(cx, AppConfig::default(), Panel::Copilot);
    view.read_with(&visual, |view, cx| {
        assert!(view.configured_usernames(cx).is_empty());
        assert_eq!(view.saved_copilot(cx).gh_account, "");
    });
    assert!(NO_ACCOUNTS_WARNING.starts_with("No GitHub accounts configured."));
    assert!(visual.debug_bounds("copilot-no-accounts-warning").is_some());
    assert!(visual.debug_bounds("copilot-config-summary").is_some());
}

/// A save Convex acknowledged without a fresh snapshot must not leave the
/// picker on the old account, or choosing that account again would be ignored.
#[gpui_kit::test]
fn an_acknowledged_save_without_a_reread_shows_the_saved_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.github.accounts = vec![account("one", "team", None), account("two", "team", None)];
    config.copilot.gh_account = "one".into();
    let (mut visual, view) = open(cx, config.clone(), Panel::Copilot);
    view.update(&mut visual, |view, cx| {
        view.snapshot = Some(SettingsSnapshot {
            accounts: Vec::new(),
            pr: config.pr.clone(),
            copilot: config.copilot.clone(),
        });
        assert_eq!(view.saved_copilot(cx).gh_account, "one");
        view.show_acknowledged(&SyncedEdit::CopilotAccount("two".into()));
        assert_eq!(view.saved_copilot(cx).gh_account, "two");
        view.show_acknowledged(&SyncedEdit::CopilotModel(" fixture-model ".into()));
        assert_eq!(view.saved_copilot(cx).model, "fixture-model");
    });
}

/// A model list requested for the previous account must not be installed
/// after another account is chosen, even while the save is still pending.
#[gpui_kit::test]
fn models_requested_for_the_previous_account_are_dropped(cx: &mut gpui_kit::TestAppContext) {
    let mut config = AppConfig::default();
    config.github.accounts = vec![account("one", "team", None), account("two", "team", None)];
    config.copilot.gh_account = "one".into();
    let (mut visual, view) = open(cx, config, Panel::Copilot);
    let model = |id: &str| buddy_core::copilot_models::Model {
        id: id.into(),
        name: id.into(),
        billing_multiplier: 1.0,
        is_disabled: false,
    };
    view.update(&mut visual, |view, cx| {
        let requested = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.models_loading = true;
        view.forget_models();
        assert!(!view.models_loading);
        // Simulate a newer request in flight before the stale one completes.
        view.models_loading = true;
        view.finish_models(
            requested,
            cli_gen,
            "one",
            Ok(("one".into(), vec![model("only-for-one")])),
            cx,
        );
        assert!(view.models.is_empty());
        assert!(
            view.models_loading,
            "stale response must not clear a newer request's loading state"
        );
        let current = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.finish_models(
            current,
            cli_gen,
            "one",
            Ok(("one".into(), vec![model("current")])),
            cx,
        );
        assert_eq!(view.models.len(), 1);
        assert!(!view.models_loading);
    });
}

/// A synced reload that changes the account hides the previous account's
/// models, so none of them can be saved as the new account's default.
#[gpui_kit::test]
fn a_synced_account_change_hides_the_previous_accounts_models(cx: &mut gpui_kit::TestAppContext) {
    let mut config = AppConfig::default();
    config.github.accounts = vec![account("one", "team", None), account("two", "team", None)];
    config.copilot.gh_account = "one".into();
    let (mut visual, view) = open(cx, config.clone(), Panel::Copilot);
    let model = buddy_core::copilot_models::Model {
        id: "only-for-one".into(),
        name: "Only for one".into(),
        billing_multiplier: 1.0,
        is_disabled: false,
    };
    view.update(&mut visual, |view, cx| {
        let generation = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.finish_models(
            generation,
            cli_gen,
            "one",
            Ok(("one".into(), vec![model])),
            cx,
        );
        assert_eq!(view.current_models(cx).len(), 1);
        let mut synced = config.copilot.clone();
        synced.gh_account = "two".into();
        view.snapshot = Some(SettingsSnapshot {
            accounts: Vec::new(),
            pr: config.pr.clone(),
            copilot: synced,
        });
        assert!(view.current_models(cx).is_empty());
    });
}

#[test]
fn model_picker_keeps_all_models_orders_disabled_last_and_formats_billing() {
    let mut models: Vec<buddy_core::copilot_models::Model> = (0..25)
        .map(|index| buddy_core::copilot_models::Model {
            id: format!("model-{index}"),
            name: format!("Model {index}"),
            billing_multiplier: if index == 0 { 3.0 } else { 1.0 },
            is_disabled: index == 1,
        })
        .collect();
    models.push(buddy_core::copilot_models::Model {
        id: "disabled-premium".into(),
        name: "Disabled Premium".into(),
        billing_multiplier: 5.0,
        is_disabled: true,
    });
    let choices = model_choices_for(&models, "custom-saved-model");
    // All 26 discovered models plus the saved custom model ID (no 20-item cap).
    assert_eq!(choices.len(), 27);
    assert_eq!(choices[0].label.as_ref(), "Model 0 (model-0) · 3x");
    assert!(!choices[0].is_disabled);
    assert_eq!(
        choices[24].label.as_ref(),
        "Model 1 (model-1) (Disabled by policy)"
    );
    assert!(choices[24].is_disabled);
    assert_eq!(
        choices[25].label.as_ref(),
        "Disabled Premium (disabled-premium) · 5x (Disabled by policy)"
    );
    assert!(choices[25].is_disabled);
    assert_eq!(choices[26].id, "custom-saved-model");
    assert_eq!(choices[26].label.as_ref(), "custom-saved-model (Custom)");
    use gpui_kit::component::searchable_list::SearchableListItem as _;
    assert!(!choices[0].disabled());
    assert!(choices[24].disabled());
    assert!(choices[25].disabled());
}

#[gpui_kit::test]
fn model_picker_search_filters_by_name_and_id(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::component::searchable_list::{SearchableListDelegate as _, SearchableVec};
    let choices = model_choices_for(
        &[
            buddy_core::copilot_models::Model {
                id: "claude-opus-4.6".into(),
                name: "Claude Opus".into(),
                billing_multiplier: 3.0,
                is_disabled: false,
            },
            buddy_core::copilot_models::Model {
                id: "gpt-4.1".into(),
                name: "GPT 4.1".into(),
                billing_multiplier: 1.0,
                is_disabled: false,
            },
        ],
        "",
    );
    let mut delegate = SearchableVec::new(choices);
    let (mut visual, _) = open(cx, AppConfig::default(), Panel::Copilot);
    visual.update(|window, cx| {
        drop(delegate.perform_search("opus", window, cx));
        assert_eq!(delegate.items_count(0), 1);
        assert_eq!(
            delegate
                .item(gpui_kit::component::IndexPath::new(0))
                .unwrap()
                .id,
            "claude-opus-4.6"
        );
        drop(delegate.perform_search("gpt-4.1", window, cx));
        assert_eq!(delegate.items_count(0), 1);
        assert_eq!(
            delegate
                .item(gpui_kit::component::IndexPath::new(0))
                .unwrap()
                .id,
            "gpt-4.1"
        );
        drop(delegate.perform_search("", window, cx));
        assert_eq!(delegate.items_count(0), 2);
    });
}

#[gpui_kit::test]
fn model_discovery_feedback_never_clobbers_saved_status_and_blocks_disabled_models(
    cx: &mut gpui_kit::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.github.accounts = vec![account("one", "team", None)];
    config.copilot.gh_account = "one".into();
    config.copilot.model = "enabled-model".into();
    let (mut visual, view) = open(cx, config.clone(), Panel::Copilot);
    view.update(&mut visual, |view, cx| {
        view.snapshot = Some(SettingsSnapshot {
            accounts: Vec::new(),
            pr: config.pr.clone(),
            copilot: config.copilot.clone(),
        });
        view.status = Some("Saved".into());
        let generation = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.finish_models(
            generation,
            cli_gen,
            "one",
            Err(buddy_core::copilot_models::ListError {
                resolved_account: Some("one".into()),
                message: "Sign in with GitHub CLI for the selected account.",
            }),
            cx,
        );
        assert_eq!(view.status.as_deref(), Some("Saved"));
        assert_eq!(
            view.models_error.as_deref(),
            Some("Sign in with GitHub CLI for the selected account.")
        );

        view.finish_models(
            generation,
            cli_gen,
            "one",
            Ok((
                "one".into(),
                vec![
                    buddy_core::copilot_models::Model {
                        id: "enabled-model".into(),
                        name: "Enabled".into(),
                        billing_multiplier: 1.0,
                        is_disabled: false,
                    },
                    buddy_core::copilot_models::Model {
                        id: "blocked-model".into(),
                        name: "Blocked".into(),
                        billing_multiplier: 3.0,
                        is_disabled: true,
                    },
                ],
            )),
            cx,
        );
        assert_eq!(view.status.as_deref(), Some("Saved"));
        assert!(view.models_error.is_none());
        assert_eq!(
            view.models_status.as_deref(),
            Some("2 models available for this account")
        );

        view.pending_model_selects = false;
        view.handle_model_select(false, "blocked-model".into(), cx);
        assert!(!view.busy);
        assert!(view.pending_model_selects);
        assert_eq!(
            view.models_error.as_deref(),
            Some("This model is disabled by policy for the selected account.")
        );
        assert_eq!(view.saved_copilot(cx).model, "enabled-model");

        // Manual Save buttons for Model ID and Premium model ID enforce the same policy check.
        view.models_error = None;
        view.pending_model_selects = false;
        view.save_model_id(false, " blocked-model ".into(), cx);
        assert!(!view.busy);
        assert!(view.pending_model_selects);
        assert_eq!(
            view.models_error.as_deref(),
            Some("This model is disabled by policy for the selected account.")
        );
        view.models_error = None;
        view.pending_model_selects = false;
        view.save_model_id(true, "blocked-model".into(), cx);
        assert!(!view.busy);
        assert!(view.pending_model_selects);
        assert_eq!(
            view.models_error.as_deref(),
            Some("This model is disabled by policy for the selected account.")
        );
    });
    visual.run_until_parked();
    assert!(
        visual
            .debug_bounds("copilot-default-model-select")
            .is_some()
    );
    assert!(
        visual
            .debug_bounds("copilot-premium-model-select")
            .is_some()
    );
    assert!(visual.debug_bounds("copilot-models-error").is_some());
}

#[gpui_kit::test]
fn external_cli_login_change_invalidates_cached_models_for_active_cli_account(
    cx: &mut gpui_kit::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.copilot.gh_account = String::new();
    let (mut visual, view) = open(cx, config, Panel::Copilot);
    view.update(&mut visual, |view, cx| {
        // Startup relabeling only applies while the initial lookup is healthy/in-flight.
        view.models_requested_key = Some((String::new(), None));
        view.models_loading = true;
        view.apply_active_cli_account(Some("octo".into()), cx);
        assert_eq!(
            view.models_requested_key,
            Some((String::new(), Some("octo".into())))
        );
        let generation = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.finish_models(
            generation,
            cli_gen,
            "",
            Ok((
                "octo".into(),
                vec![buddy_core::copilot_models::Model {
                    id: "octo-model".into(),
                    name: "Octo Model".into(),
                    billing_multiplier: 1.0,
                    is_disabled: false,
                }],
            )),
            cx,
        );
        assert_eq!(view.current_models(cx).len(), 1);
        assert_eq!(view.active_cli_account.as_deref(), Some("octo"));

        // Manual refresh after an external `gh auth switch` updates the picker's
        // displayed active CLI login to match the account that answered.
        let generation = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.finish_models(
            generation,
            cli_gen,
            "",
            Ok((
                "switched-user".into(),
                vec![buddy_core::copilot_models::Model {
                    id: "switched-model".into(),
                    name: "Switched Model".into(),
                    billing_multiplier: 1.0,
                    is_disabled: false,
                }],
            )),
            cx,
        );
        assert_eq!(view.active_cli_account.as_deref(), Some("switched-user"));
        assert_eq!(
            view.models_requested_key,
            Some((String::new(), Some("switched-user".into())))
        );

        // An older catalog response for a different CLI login must not clobber
        // a newer CLI account check or install the stale account's models.
        let older_cli_gen = view.cli_account_generation;
        view.cli_account_generation = older_cli_gen.wrapping_add(1);
        let newer_cli_gen = view.cli_account_generation;
        view.finish_models(
            generation,
            older_cli_gen,
            "",
            Ok((
                "stale-user".into(),
                vec![buddy_core::copilot_models::Model {
                    id: "stale-model".into(),
                    name: "Stale Model".into(),
                    billing_multiplier: 1.0,
                    is_disabled: false,
                }],
            )),
            cx,
        );
        assert_eq!(view.cli_account_generation, newer_cli_gen);
        assert_eq!(view.active_cli_account.as_deref(), Some("switched-user"));
        assert!(view.current_models(cx).is_empty());
        assert!(view.models_requested_key.is_none());

        // Signing in after an unauthenticated lookup failed must clear the failed
        // key so discovery runs for the newly authenticated account.
        view.active_cli_account = None;
        view.models.clear();
        view.models_loading = false;
        view.models_requested_key = Some((String::new(), None));
        view.models_error = Some("Sign in with GitHub CLI before loading models.".into());
        view.apply_active_cli_account(Some("signed-in".into()), cx);
        assert!(view.models_error.is_none());
        assert!(view.models_requested_key.is_none());

        // External `gh auth switch` detected on re-entry invalidates stale models.
        view.finish_models(
            view.models_generation,
            view.cli_account_generation,
            "",
            Ok((
                "signed-in".into(),
                vec![buddy_core::copilot_models::Model {
                    id: "signed-in-model".into(),
                    name: "Signed In Model".into(),
                    billing_multiplier: 1.0,
                    is_disabled: false,
                }],
            )),
            cx,
        );
        let before_switch_gen = view.models_generation;
        view.apply_active_cli_account(Some("hubot".into()), cx);
        assert!(view.current_models(cx).is_empty());
        assert!(view.models_requested_key.is_none());
        assert_ne!(view.models_generation, before_switch_gen);
    });
}

#[gpui_kit::test]
fn arriving_catalog_warns_when_saved_model_is_disabled_by_policy(
    cx: &mut gpui_kit::TestAppContext,
) {
    let mut config = AppConfig::default();
    config.copilot.gh_account = "one".into();
    config.copilot.model = "blocked-model".into();
    let (mut visual, view) = open(cx, config.clone(), Panel::Copilot);
    view.update(&mut visual, |view, cx| {
        view.snapshot = Some(SettingsSnapshot {
            accounts: Vec::new(),
            pr: config.pr.clone(),
            copilot: config.copilot.clone(),
        });
        let generation = view.models_generation;
        let cli_gen = view.cli_account_generation;
        view.finish_models(
            generation,
            cli_gen,
            "one",
            Ok((
                "one".into(),
                vec![
                    buddy_core::copilot_models::Model {
                        id: "enabled-model".into(),
                        name: "Enabled".into(),
                        billing_multiplier: 1.0,
                        is_disabled: false,
                    },
                    buddy_core::copilot_models::Model {
                        id: "blocked-model".into(),
                        name: "Blocked".into(),
                        billing_multiplier: 1.0,
                        is_disabled: true,
                    },
                ],
            )),
            cx,
        );
        assert_eq!(
            view.models_error.as_deref(),
            Some(
                "The configured model 'blocked-model' is disabled by policy for this account. Choose an enabled model."
            )
        );
        // Saving an enabled replacement clears the disabled-model warning on resync.
        view.show_acknowledged(&SyncedEdit::CopilotModel("enabled-model".into()));
        view.pending_model_selects = true;
        cx.notify();
    });
    visual.run_until_parked();
    view.read_with(&visual, |view, _| {
        assert!(view.models_error.is_none());
    });
}
