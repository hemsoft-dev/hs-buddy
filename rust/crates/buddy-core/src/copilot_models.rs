//! Read-only model discovery through the same packaged SDK runtime as chat.
use crate::copilot_runs::Failure;
use serde::Deserialize;

fn default_billing_multiplier() -> f64 {
    1.0
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Model {
    pub id: String,
    pub name: String,
    #[serde(default = "default_billing_multiplier")]
    pub billing_multiplier: f64,
    #[serde(default)]
    pub is_disabled: bool,
}

impl Model {
    /// Matches `ModelPicker.tsx`: hide multipliers `<= 1x`; show ` · {m}x` above `1x`.
    pub fn billing_label(&self) -> String {
        billing_label(self.billing_multiplier)
    }
}

pub fn billing_label(multiplier: f64) -> String {
    if !multiplier.is_finite() || multiplier <= 1.0 {
        String::new()
    } else if multiplier.fract().abs() < f64::EPSILON && multiplier <= u64::MAX as f64 {
        format!(" · {}x", multiplier as u64)
    } else {
        format!(" · {multiplier}x")
    }
}

fn safe_text(value: &str) -> bool {
    !value.is_empty() && value.len() <= 200 && !value.chars().any(char::is_control)
}

pub(crate) fn from_sdk(
    models: Vec<github_copilot_sdk::types::Model>,
) -> Result<Vec<Model>, Failure> {
    if models.len() > 500 {
        return Err(Failure::ServiceUnavailable);
    }
    let mut result = Vec::new();
    for model in models {
        if !safe_text(&model.id)
            || !safe_text(&model.name)
            || result.iter().any(|row: &Model| row.id == model.id)
        {
            return Err(Failure::ServiceUnavailable);
        }
        let billing_multiplier = model
            .billing
            .and_then(|billing| billing.multiplier)
            .filter(|multiplier| multiplier.is_finite() && *multiplier >= 0.0)
            .unwrap_or(1.0);
        let is_disabled = matches!(
            model.policy.as_ref().map(|policy| &policy.state),
            Some(github_copilot_sdk::rpc::ModelPolicyState::Disabled)
        );
        result.push(Model {
            id: model.id,
            name: model.name,
            billing_multiplier,
            is_disabled,
        });
    }
    Ok(result)
}

fn fixture_stage(enabled: bool, stage: &'static str) {
    if enabled {
        // The fixture is CI-owned; never log account names, paths or SDK errors.
        log::warn!("Native model discovery phase: {stage}");
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListError {
    pub resolved_account: Option<String>,
    pub message: &'static str,
}

pub async fn list(account: &str) -> Result<Vec<Model>, &'static str> {
    list_with_account(account)
        .await
        .map(|(_, models)| models)
        .map_err(|error| error.message)
}

/// Like `list`, also returning the resolved GitHub CLI account that answered
/// (or failed) the catalog lookup so Settings can keep its active CLI label
/// synchronized with the fetched catalog.
pub async fn list_with_account(account: &str) -> Result<(String, Vec<Model>), ListError> {
    let fail = |resolved_account: Option<String>, message: &'static str| ListError {
        resolved_account,
        message,
    };
    if account.trim().is_empty() && std::env::var_os("BUDDY_COPILOT_FIXTURE").is_some() {
        return Err(fail(None, "Choose the synthetic qualification account."));
    }
    let account = if account.trim().is_empty() {
        crate::gh::active_account()
            .await
            .ok_or_else(|| fail(None, "Sign in with GitHub CLI before loading models."))?
    } else {
        crate::gh::assert_valid_slug(account)
            .map_err(|_| fail(None, "Choose a valid GitHub CLI account."))?;
        account.to_owned()
    };
    let resolved = Some(account.clone());
    let owned = crate::config::config_path()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join("native-assistant")))
        .ok_or_else(|| {
            fail(
                resolved.clone(),
                "The private assistant directory is unavailable.",
            )
        })?;
    let executable = std::env::current_exe().map_err(|_| {
        fail(
            resolved.clone(),
            "The packaged assistant runtime is unavailable.",
        )
    })?;
    let fixture = crate::copilot_fixture::load(&owned)
        .map_err(|_| fail(resolved.clone(), "The offline model fixture is invalid."))?;
    if let Some(fixture) = &fixture {
        fixture.identity(&account, None).map_err(|_| {
            fail(
                resolved.clone(),
                "Choose the synthetic qualification account.",
            )
        })?;
    }
    // Fail fast on missing GitHub CLI credentials before unpacking or preparing
    // the packaged SDK runtime, so unauthenticated settings views stay responsive.
    let token = if fixture.is_some() {
        None
    } else {
        Some(crate::gh::auth_token(&account).await.map_err(|_| {
            fail(
                resolved.clone(),
                "Sign in with GitHub CLI for the selected account.",
            )
        })?)
    };
    let diagnostics = fixture.is_some();
    fixture_stage(diagnostics, "preparing runtime");
    let program = crate::copilot_runtime::prepare(executable, owned.join("runtime"))
        .await
        .map_err(|_| {
            fail(
                resolved.clone(),
                "The packaged assistant runtime could not be prepared.",
            )
        })?;
    fixture_stage(diagnostics, "runtime prepared");
    let turns = owned.join("turns");
    crate::copilot_sdk::private_directory(&turns).map_err(|_| {
        fail(
            resolved.clone(),
            "The private assistant directory is unavailable.",
        )
    })?;
    let directory = tempfile::Builder::new()
        .prefix("models-")
        .tempdir_in(turns)
        .map_err(|_| {
            fail(
                resolved.clone(),
                "The private assistant directory is unavailable.",
            )
        })?;
    fixture_stage(diagnostics, "starting SDK");
    let runtime = crate::copilot_sdk::AssistantRuntime::start_with_fixture(
        program.program(),
        directory.path(),
        token,
        fixture,
    )
    .await
    .map_err(|_| {
        fail(
            resolved.clone(),
            "The packaged assistant runtime could not start.",
        )
    })?;
    fixture_stage(diagnostics, "loading catalog");
    let result = runtime.models(&account).await;
    fixture_stage(
        diagnostics,
        if result.is_ok() {
            "catalog received"
        } else {
            "catalog unavailable"
        },
    );
    let stopped = runtime.stop().await;
    fixture_stage(
        diagnostics,
        if stopped.is_ok() {
            "SDK stopped"
        } else {
            "SDK stop unconfirmed"
        },
    );
    drop(runtime);
    let cleaned = directory.close();
    fixture_stage(
        diagnostics,
        if cleaned.is_ok() {
            "state removed"
        } else {
            "state cleanup unconfirmed"
        },
    );
    if stopped.is_err() || cleaned.is_err() {
        return Err(fail(
            resolved,
            "Assistant cleanup could not be confirmed. Try loading models again.",
        ));
    }
    match result {
        Ok(models) => Ok((account, models)),
        Err(Failure::AuthenticationRequired) => Err(fail(
            resolved,
            "Copilot is not authenticated as the selected GitHub account.",
        )),
        Err(_) => Err(fail(
            resolved,
            "Model discovery is unavailable. Check account access and retry.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn model(id: &str) -> github_copilot_sdk::types::Model {
        serde_json::from_value(
            serde_json::json!({"id":id,"name":id,"capabilities":{"supports":{},"limits":{}}}),
        )
        .unwrap()
    }
    #[test]
    fn rejects_unsafe_duplicate_or_unbounded_model_lists() {
        assert!(from_sdk(vec![model("unsafe\nmodel")]).is_err());
        assert!(from_sdk(vec![model("same"), model("same")]).is_err());
        assert!(
            from_sdk(
                (0..501)
                    .map(|index| model(&format!("model-{index}")))
                    .collect()
            )
            .is_err()
        );
        assert_eq!(
            from_sdk(vec![model("synthetic-model")]).unwrap()[0].id,
            "synthetic-model"
        );
    }
    #[test]
    fn maps_billing_multiplier_and_policy_disabled_state() {
        let enabled: github_copilot_sdk::types::Model = serde_json::from_value(serde_json::json!({
            "id": "claude-opus-4.6",
            "name": "Claude Opus 4.6",
            "capabilities": {"supports": {}, "limits": {}},
            "billing": {"multiplier": 3.0},
            "policy": {"state": "enabled"}
        }))
        .unwrap();
        let disabled: github_copilot_sdk::types::Model =
            serde_json::from_value(serde_json::json!({
                "id": "gpt-5.2",
                "name": "GPT 5.2",
                "capabilities": {"supports": {}, "limits": {}},
                "billing": {"multiplier": 0.33},
                "policy": {"state": "disabled"}
            }))
            .unwrap();
        let default_row = model("gpt-4.1");
        let parsed = from_sdk(vec![enabled, disabled, default_row]).unwrap();
        assert_eq!(parsed[0].billing_multiplier, 3.0);
        assert_eq!(parsed[0].billing_label(), " · 3x");
        assert!(!parsed[0].is_disabled);
        assert_eq!(parsed[1].billing_multiplier, 0.33);
        assert_eq!(parsed[1].billing_label(), "");
        assert!(parsed[1].is_disabled);
        assert_eq!(parsed[2].billing_multiplier, 1.0);
        assert_eq!(parsed[2].billing_label(), "");
        assert!(!parsed[2].is_disabled);
        assert_eq!(billing_label(1.5), " · 1.5x");
        assert_eq!(billing_label(f64::NAN), "");
    }

    #[tokio::test]
    async fn invalid_account_never_reads_credentials_or_launches_runtime() {
        assert!(list("invalid/account").await.is_err());
    }
}
