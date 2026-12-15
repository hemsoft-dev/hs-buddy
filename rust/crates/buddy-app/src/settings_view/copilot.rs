//! Copilot SDK panel: the configured-account picker, the model fields and the
//! `Current Configuration` summary (`SettingsCopilot.tsx`).
use super::*;
use buddy_core::config::CopilotConfig;
use buddy_core::copilot_models::Model;
use gpui_kit::SharedString;
use gpui_kit::component::searchable_list::SearchableListItem;

/// One choice in the searchable Copilot model picker (`ModelPicker.tsx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ModelChoice {
    pub id: String,
    pub label: SharedString,
    pub is_disabled: bool,
}

impl SearchableListItem for ModelChoice {
    type Value = String;
    fn title(&self) -> SharedString {
        self.label.clone()
    }
    fn value(&self) -> &String {
        &self.id
    }
    fn disabled(&self) -> bool {
        self.is_disabled
    }
}

/// Build searchable dropdown choices matching `ModelPicker.tsx`: enabled models
/// first with billing multiplier labels (`> 1x`), followed by policy-disabled
/// models clearly marked. A saved custom model ID outside the discovered list
/// stays visible and selected.
pub(super) fn model_choices_for(models: &[Model], current: &str) -> Vec<ModelChoice> {
    if models.is_empty() {
        return Vec::new();
    }
    let format_choice = |model: &Model| {
        let billing = model.billing_label();
        let label = if model.is_disabled {
            format!(
                "{} ({}){} (Disabled by policy)",
                model.name, model.id, billing
            )
        } else {
            format!("{} ({}){}", model.name, model.id, billing)
        };
        ModelChoice {
            id: model.id.clone(),
            label: label.into(),
            is_disabled: model.is_disabled,
        }
    };
    let mut choices: Vec<ModelChoice> = models
        .iter()
        .filter(|model| !model.is_disabled)
        .map(format_choice)
        .chain(
            models
                .iter()
                .filter(|model| model.is_disabled)
                .map(format_choice),
        )
        .collect();
    if !current.is_empty() && !models.iter().any(|model| model.id == current) {
        choices.push(ModelChoice {
            id: current.to_string(),
            label: format!("{current} (Custom)").into(),
            is_disabled: false,
        });
    }
    choices
}

/// One choice in the Copilot account picker (`AccountPicker`, select variant).
#[derive(Debug, PartialEq, Eq)]
pub(super) struct AccountChoice {
    pub value: String,
    pub label: String,
    pub selected: bool,
}

/// `useGitHubAccounts().uniqueUsernames`: configured usernames, first
/// occurrence first, so one user in two organizations is offered once.
pub(super) fn unique_usernames<'a>(usernames: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut unique: Vec<String> = Vec::new();
    for username in usernames {
        if !unique.iter().any(|known| known == username) {
            unique.push(username.to_string());
        }
    }
    unique
}

/// `AccountPicker`: the active CLI account first, then each configured user.
/// A saved account that is no longer configured stays listed and selected, so
/// the picker never shows a different account than the one prompts will use.
pub(super) fn account_choices(
    saved: &str,
    usernames: &[String],
    active: Option<&str>,
) -> Vec<AccountChoice> {
    let mut choices = vec![AccountChoice {
        value: String::new(),
        label: match active {
            Some(active) => format!("Use active CLI account ({active})"),
            None => "Use active CLI account".into(),
        },
        selected: saved.is_empty(),
    }];
    choices.extend(usernames.iter().map(|username| AccountChoice {
        value: username.clone(),
        label: username.clone(),
        selected: saved == username,
    }));
    if !saved.is_empty() && !usernames.iter().any(|username| username == saved) {
        choices.push(AccountChoice {
            value: saved.into(),
            label: saved.into(),
            selected: true,
        });
    }
    choices
}

/// `CopilotConfigSummary`: the account line's empty state.
pub(super) fn summary_account(saved: &str) -> &str {
    if saved.is_empty() {
        "Active CLI account"
    } else {
        saved
    }
}

pub(super) const NO_ACCOUNTS_WARNING: &str =
    "No GitHub accounts configured. Add accounts in the Accounts settings page.";

impl SettingsView {
    /// The synced Copilot settings, or the local mirror before Convex loads.
    pub(super) fn saved_copilot(&self, cx: &App) -> CopilotConfig {
        self.snapshot
            .as_ref()
            .map(|snapshot| snapshot.copilot.clone())
            .unwrap_or_else(|| Settings::global(cx).config.copilot.clone())
    }

    /// The accounts the Accounts panel lists: Convex's, or the cached mirror.
    pub(super) fn configured_usernames(&self, cx: &App) -> Vec<String> {
        match &self.snapshot {
            Some(snapshot) => unique_usernames(
                snapshot
                    .accounts
                    .iter()
                    .map(|record| record.username.as_str()),
            ),
            None => unique_usernames(
                Settings::global(cx)
                    .config
                    .github
                    .accounts
                    .iter()
                    .map(|account| account.username.as_str()),
            ),
        }
    }

    /// `AccountPicker` reads the active `gh` login for its first choice.
    pub(super) fn detect_active_account(&mut self, cx: &mut Context<Self>) {
        self.cli_account_generation = self.cli_account_generation.wrapping_add(1);
        let generation = self.cli_account_generation;
        self.run(
            cx,
            async { buddy_core::gh::active_account().await },
            move |this, account, cx| {
                if this.cli_account_generation != generation {
                    return;
                }
                this.apply_active_cli_account(account, cx);
            },
        );
    }

    pub(super) fn apply_active_cli_account(
        &mut self,
        account: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let previous = std::mem::replace(&mut self.active_cli_account, account);
        if self.panel == Panel::Copilot && self.saved_copilot(cx).gh_account.is_empty() {
            // Relabel only a healthy in-flight or matching lookup from startup;
            // if the earlier lookup failed or resolved a different CLI login,
            // clear it and reload for the newly detected login.
            let matches_resolved = self
                .models_resolved_cli_account
                .as_deref()
                .zip(self.active_cli_account.as_deref())
                .is_none_or(|(resolved, active)| resolved.eq_ignore_ascii_case(active));
            if previous.is_none()
                && let Some(active) = self.active_cli_account.clone()
                && self.models_requested_key == Some((String::new(), None))
                && (self.models_loading || !self.models.is_empty())
                && self.models_error.is_none()
                && matches_resolved
            {
                self.models_requested_key = Some((String::new(), Some(active)));
            } else if previous != self.active_cli_account || !matches_resolved {
                self.forget_models();
                self.maybe_auto_load_models(cx);
            }
        }
    }

    pub(super) fn models_account_key(&self, cx: &App) -> (String, Option<String>) {
        let saved = self.saved_copilot(cx).gh_account;
        let active = if saved.is_empty() {
            self.active_cli_account.clone()
        } else {
            None
        };
        (saved, active)
    }

    pub(super) fn maybe_auto_load_models(&mut self, cx: &mut Context<Self>) {
        if self.panel != Panel::Copilot || self.busy || !cx.has_global::<Runtime>() {
            return;
        }
        let key = self.models_account_key(cx);
        if self.models_requested_key.as_ref() == Some(&key) {
            return;
        }
        self.load_models(false, cx);
    }

    /// Another account was chosen: clear the list and drop any request still
    /// running for the previous account.
    pub(super) fn forget_models(&mut self) {
        self.models.clear();
        self.models_account.clear();
        self.models_resolved_cli_account = None;
        self.models_loading = false;
        self.models_error = None;
        self.models_status = None;
        self.models_requested_key = None;
        self.pending_model_selects = true;
        self.models_generation += 1;
    }

    pub(super) fn save_model_id(&mut self, premium: bool, value: String, cx: &mut Context<Self>) {
        let trimmed = value.trim();
        let is_disabled = !trimmed.is_empty()
            && self
                .current_models(cx)
                .iter()
                .any(|model| model.id == trimmed && model.is_disabled);
        if is_disabled {
            self.models_error =
                Some("This model is disabled by policy for the selected account.".into());
            self.pending_model_selects = true;
            cx.notify();
            return;
        }
        if self.models_error.as_deref()
            == Some("This model is disabled by policy for the selected account.")
        {
            self.models_error = None;
        }
        let edit = if premium {
            SyncedEdit::PremiumModel(value)
        } else {
            SyncedEdit::CopilotModel(value)
        };
        self.backend(BackendCommand::Preference(edit), cx);
    }

    pub(super) fn handle_model_select(
        &mut self,
        premium: bool,
        id: String,
        cx: &mut Context<Self>,
    ) {
        if self.busy || self.models_loading || self.must_reload || self.snapshot.is_none() {
            self.pending_model_selects = true;
            cx.notify();
            return;
        }
        let saved = self.saved_copilot(cx);
        let current = if premium {
            saved.premium_model
        } else {
            saved.model
        };
        if current == id {
            return;
        }
        self.save_model_id(premium, id, cx);
    }

    /// Choosing an account saves it at once, as Electron's picker does.
    fn select_copilot_account(&mut self, value: String, cx: &mut Context<Self>) {
        if value == self.saved_copilot(cx).gh_account {
            return;
        }
        self.forget_models();
        if value.is_empty() {
            self.detect_active_account(cx);
        }
        self.backend(
            BackendCommand::Preference(SyncedEdit::CopilotAccount(value)),
            cx,
        );
    }

    fn copilot_account_section(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let saved = self.saved_copilot(cx).gh_account;
        let usernames = self.configured_usernames(cx);
        let disabled = self.busy || self.must_reload || self.snapshot.is_none();
        let muted = cx.theme().muted_foreground;
        let choices = account_choices(&saved, &usernames, self.active_cli_account.as_deref());
        v_flex()
            .gap_2()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("GitHub Account"),
            )
            .child(div().child(
                "Choose which GitHub CLI account to use when running Copilot SDK prompts. \
                 The selected account determines billing and available models.",
            ))
            .child(
                h_flex()
                    .debug_selector(|| "copilot-account-picker".into())
                    .flex_wrap()
                    .gap_2()
                    .children(choices.into_iter().enumerate().map(|(index, choice)| {
                        let value = choice.value;
                        Button::new(format!("copilot-account-{index}"))
                            .label(choice.label)
                            .selected(choice.selected)
                            .disabled(disabled)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_copilot_account(value.clone(), cx)
                            }))
                    })),
            )
            .child(div().text_color(muted).child(
                "When set to a specific account, Buddy runs Copilot prompts with that \
                 account's GitHub CLI sign-in, without switching the active gh account. Leave \
                 empty to use whichever account is currently active.",
            ))
            .when(usernames.is_empty(), |section| {
                section.child(
                    div()
                        .debug_selector(|| "copilot-no-accounts-warning".into())
                        .text_color(cx.theme().danger)
                        .child(NO_ACCOUNTS_WARNING),
                )
            })
    }

    fn copilot_summary(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let saved = self.saved_copilot(cx);
        let mono = cx.theme().mono_font_family.clone();
        v_flex()
            .gap_2()
            .child(
                div()
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Current Configuration"),
            )
            .child(
                v_flex()
                    .debug_selector(|| "copilot-config-summary".into())
                    .gap_1()
                    .p_4()
                    .rounded_md()
                    .border_1()
                    .border_color(cx.theme().border)
                    .bg(cx.theme().secondary)
                    .child(format!("Account: {}", summary_account(&saved.gh_account)))
                    .child(
                        h_flex()
                            .gap_1()
                            .child("Model:")
                            .child(div().font_family(mono).child(saved.model)),
                    ),
            )
    }

    pub(super) fn copilot(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let disabled = self.busy || self.must_reload || self.snapshot.is_none();
        let has_models = !self.current_models(cx).is_empty();
        let muted = cx.theme().muted_foreground;
        let danger = cx.theme().danger;
        v_flex()
            .gap_4()
            .child(self.copilot_account_section(cx))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .child(
                                div()
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .child("Default Model"),
                            )
                            .child(
                                Button::new("load-copilot-models")
                                    .label(if self.models_loading {
                                        "Loading models…"
                                    } else {
                                        "Refresh models"
                                    })
                                    .disabled(self.models_loading || self.busy)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.load_models(true, cx);
                                    })),
                            ),
                    )
                    .when(self.models_loading, |section| {
                        section.child(
                            div()
                                .debug_selector(|| "copilot-models-loading".into())
                                .text_color(muted)
                                .child("Loading available models…"),
                        )
                    })
                    .when(!self.models_loading, |section| {
                        section
                            .children(self.models_error.clone().map(|error| {
                                div()
                                    .debug_selector(|| "copilot-models-error".into())
                                    .text_color(danger)
                                    .child(error)
                            }))
                            .children(
                                self.models_error
                                    .is_none()
                                    .then(|| self.models_status.clone())
                                    .flatten()
                                    .map(|status| {
                                        div()
                                            .debug_selector(|| "copilot-models-status".into())
                                            .text_color(muted)
                                            .child(status)
                                    }),
                            )
                    })
                    .when(has_models, |section| {
                        section.child(
                            div()
                                .debug_selector(|| "copilot-default-model-select".into())
                                .child(
                                    Select::new(&self.default_model_select)
                                        .accessibility_label("Default Model")
                                        .disabled(disabled || self.models_loading)
                                        .search_placeholder("Search models…"),
                                ),
                        )
                    })
                    .child(self.field(
                        "model",
                        "Model ID",
                        |this, value, cx| this.save_model_id(false, value, cx),
                        cx,
                    )),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Premium Model"),
                    )
                    .when(has_models, |section| {
                        section.child(
                            div()
                                .debug_selector(|| "copilot-premium-model-select".into())
                                .child(
                                    Select::new(&self.premium_model_select)
                                        .accessibility_label("Premium Model")
                                        .disabled(disabled || self.models_loading)
                                        .search_placeholder("Search models…"),
                                ),
                        )
                    })
                    .child(self.field(
                        "premium-model",
                        "Premium model ID",
                        |this, value, cx| this.save_model_id(true, value, cx),
                        cx,
                    )),
            )
            .child(self.copilot_summary(cx))
    }
}
