//! SDK process configuration. The caller supplies a verified packaged runtime
//! and a dedicated owned state directory, separate from the session reader.
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use github_copilot_sdk::handler::{
    ApproveAllHandler, DenyAllHandler, PermissionHandler, PermissionResult,
};
use github_copilot_sdk::mode::ToolSet;
use github_copilot_sdk::session::Session;
use github_copilot_sdk::types::{
    PermissionRequestData, PermissionRequestKind, RequestId, SessionConfig, SessionEvent, SessionId,
};
use github_copilot_sdk::{CliProgram, Client, ClientMode, ClientOptions, LogLevel, Transport};

use crate::copilot_runs::{Execution, Failure, Phase, RunKey};

/// Explicit Copilot SDK tool permission policy for a session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ToolPolicy {
    /// Default read-only mode: `DenyAllHandler` and empty `available_tools`.
    #[default]
    Disabled,
    /// Interactive opt-in mode (`ApproveAllHandler`), matching Electron chat.
    AllowAll,
    /// Repository-scoped opt-in mode for PR reviews (`read_only: true`) and Crew
    /// sessions (`read_only: false`). Pins `working_directory` to the canonical
    /// repository root and enforces path containment in [`ScopedRepoPermissionHandler`].
    ScopedRepo { repo_root: PathBuf, read_only: bool },
}

/// Resolves a local repository checkout under a configured GitHub account's
/// `repo_root`, ensuring `repo` is a single normal path segment and the resolved
/// directory stays canonically contained inside `repo_root`.
pub fn resolve_account_repo_path(
    config: &crate::config::AppConfig,
    account: &str,
    owner: Option<&str>,
    repo: &str,
) -> Option<PathBuf> {
    let repo = repo.trim();
    if repo.is_empty()
        || repo.chars().any(char::is_control)
        || repo.contains('/')
        || repo.contains('\\')
    {
        return None;
    }
    let mut comps = Path::new(repo).components();
    if !matches!(comps.next(), Some(Component::Normal(_))) || comps.next().is_some() {
        return None;
    }
    let account_trimmed = account.trim();
    let owner_trimmed = owner.map(str::trim).filter(|o| !o.is_empty());
    let has_root = |entry: &&crate::config::GitHubAccount| {
        entry
            .repo_root
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty())
    };
    let matched = if let Some(org) = owner_trimmed {
        // When a PR owner/org is known, require the org to match so a shared
        // username across multiple orgs never resolves the wrong checkout.
        config
            .github
            .accounts
            .iter()
            .filter(has_root)
            .find(|entry| {
                !account_trimmed.is_empty()
                    && entry.username.eq_ignore_ascii_case(account_trimmed)
                    && entry.org.eq_ignore_ascii_case(org)
            })
            .or_else(|| {
                config
                    .github
                    .accounts
                    .iter()
                    .filter(has_root)
                    .find(|entry| entry.org.eq_ignore_ascii_case(org))
            })
    } else {
        config
            .github
            .accounts
            .iter()
            .filter(has_root)
            .find(|entry| {
                !account_trimmed.is_empty() && entry.username.eq_ignore_ascii_case(account_trimmed)
            })
    }?;
    let root_raw = matched.repo_root.as_deref()?.trim();
    let canonical_root = std::fs::canonicalize(root_raw).ok()?;
    if !canonical_root.is_dir() {
        return None;
    }
    let candidate = canonical_root.join(repo);
    if !candidate.is_dir() {
        return None;
    }
    let canonical_candidate = std::fs::canonicalize(&candidate).ok()?;
    canonical_candidate
        .starts_with(&canonical_root)
        .then_some(canonical_candidate)
}

/// Permission handler enforcing repository path containment for opt-in scoped
/// PR review (`read_only = true`) and Crew (`read_only = false`) tool sessions.
#[derive(Debug, Clone)]
pub struct ScopedRepoPermissionHandler {
    canonical_root: PathBuf,
    read_only: bool,
}

impl ScopedRepoPermissionHandler {
    pub fn new(canonical_root: PathBuf, read_only: bool) -> Self {
        Self {
            canonical_root,
            read_only,
        }
    }

    pub fn evaluate(&self, data: &PermissionRequestData) -> PermissionResult {
        let payload = serde_json::Value::from(data);
        let flag = |key: &str| {
            data.extra
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false)
                || payload
                    .get(key)
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false)
        };
        if data.managed_approval_required == Some(true) || flag("managedApprovalRequired") {
            return PermissionResult::reject(Some(
                "Managed policy requires explicit approval; request denied.".into(),
            ));
        }
        if flag("requestSandboxBypass") {
            return PermissionResult::reject(Some(
                "Sandbox bypass denied by repository-scoped tool policy.".into(),
            ));
        }
        let kind = data.kind;
        let paths = collect_request_paths(&payload);
        match kind {
            Some(PermissionRequestKind::Read) => {
                if paths.is_empty()
                    || !paths
                        .iter()
                        .all(|p| path_within_root(&self.canonical_root, p, false, false))
                {
                    return PermissionResult::reject(Some(
                        "Read denied: path is outside the scoped repository.".into(),
                    ));
                }
                PermissionResult::approve_once()
            }
            Some(PermissionRequestKind::Write) => {
                if self.read_only {
                    return PermissionResult::reject(Some(
                        "Write denied: session is scoped to read-only repository tools.".into(),
                    ));
                }
                if paths.is_empty()
                    || !paths
                        .iter()
                        .all(|p| path_within_root(&self.canonical_root, p, true, true))
                {
                    return PermissionResult::reject(Some(
                        "Write denied: path is outside the scoped repository or inside .git."
                            .into(),
                    ));
                }
                PermissionResult::approve_once()
            }
            Some(PermissionRequestKind::Shell) => PermissionResult::reject(Some(
                "Shell denied: repository-scoped tool policy permits in-repo file tools only."
                    .into(),
            )),
            _ => PermissionResult::reject(Some(
                "Tool permission denied by repository-scoped policy.".into(),
            )),
        }
    }
}

#[async_trait]
impl PermissionHandler for ScopedRepoPermissionHandler {
    async fn handle(
        &self,
        _session_id: SessionId,
        _request_id: RequestId,
        data: PermissionRequestData,
    ) -> PermissionResult {
        self.evaluate(&data)
    }
}

fn collect_request_paths(value: &serde_json::Value) -> Vec<String> {
    // Covers SDK 1.0.35 wire fields (`PermissionRequestRead::path` / `resolvedPath`,
    // `PermissionRequestWrite::fileName` / `resolvedPath` / `fileEdits[].{before,after}.path`)
    // plus fallback path keys.
    const SINGLE_KEYS: [&str; 12] = [
        "path",
        "resolvedPath",
        "fileName",
        "file_name",
        "filePath",
        "file_path",
        "file",
        "targetPath",
        "destination",
        "cwd",
        "workingDirectory",
        "directory",
    ];
    const LIST_KEYS: [&str; 3] = ["paths", "files", "possiblePaths"];
    let mut out = Vec::new();
    let Some(obj) = value.as_object() else {
        return out;
    };
    for key in SINGLE_KEYS {
        if let Some(s) = obj.get(key).and_then(serde_json::Value::as_str) {
            out.push(s.to_owned());
        }
    }
    for key in LIST_KEYS {
        if let Some(arr) = obj.get(key).and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str() {
                    out.push(s.to_owned());
                }
            }
        }
    }
    collect_file_edit_paths(obj, &mut out);
    out
}

fn collect_file_edit_paths(
    obj: &serde_json::Map<String, serde_json::Value>,
    out: &mut Vec<String>,
) {
    for key in ["fileEdits", "file_edits"] {
        let Some(arr) = obj.get(key).and_then(serde_json::Value::as_array) else {
            continue;
        };
        for edit in arr {
            let Some(edit_obj) = edit.as_object() else {
                continue;
            };
            for direct in [
                "path",
                "oldPath",
                "newPath",
                "fileName",
                "filePath",
                "resolvedPath",
            ] {
                if let Some(s) = edit_obj.get(direct).and_then(serde_json::Value::as_str) {
                    out.push(s.to_owned());
                }
            }
            for side in ["before", "after"] {
                match edit_obj.get(side) {
                    Some(serde_json::Value::String(s)) => out.push(s.clone()),
                    Some(serde_json::Value::Object(side_obj)) => {
                        for field in ["path", "resolvedPath", "fileName", "filePath"] {
                            if let Some(s) = side_obj.get(field).and_then(serde_json::Value::as_str)
                            {
                                out.push(s.to_owned());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

fn contains_git_dir(path: &Path) -> bool {
    path.components().any(|c| {
        if let Component::Normal(segment) = c {
            segment
                .to_string_lossy()
                .trim_end_matches(['.', ' '])
                .eq_ignore_ascii_case(".git")
        } else {
            false
        }
    })
}

fn path_within_root(
    canonical_root: &Path,
    raw: &str,
    allow_nonexistent: bool,
    forbid_git_dir: bool,
) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return false;
    }
    let raw_path = Path::new(trimmed);
    if raw_path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return false;
    }
    let joined = if raw_path.is_absolute() {
        raw_path.to_path_buf()
    } else {
        canonical_root.join(raw_path)
    };
    if forbid_git_dir && contains_git_dir(&joined) {
        return false;
    }
    if let Ok(canon) = std::fs::canonicalize(&joined) {
        if forbid_git_dir && contains_git_dir(&canon) {
            return false;
        }
        return canon.starts_with(canonical_root);
    }
    if !allow_nonexistent {
        return false;
    }
    // Walk up from `joined` to the nearest existing ancestor. If any component
    // along the tail has symlink metadata (e.g. a dangling symlink), reject it.
    // Canonicalizing the nearest existing ancestor handles non-verbatim Windows
    // absolute paths (like `C:\repo\new.rs`) against verbatim `\\?\C:\repo`.
    let mut cursor = joined.as_path();
    let mut tail = Vec::new();
    loop {
        if let Ok(meta) = std::fs::symlink_metadata(cursor) {
            if meta.file_type().is_symlink() {
                return false;
            }
            let Ok(canon_ancestor) = std::fs::canonicalize(cursor) else {
                return false;
            };
            if !canon_ancestor.starts_with(canonical_root) {
                return false;
            }
            if forbid_git_dir && contains_git_dir(&canon_ancestor) {
                return false;
            }
            let mut probe = canon_ancestor;
            for part in tail.into_iter().rev() {
                probe.push(part);
                if forbid_git_dir && contains_git_dir(&probe) {
                    return false;
                }
                if let Ok(meta) = std::fs::symlink_metadata(&probe)
                    && meta.file_type().is_symlink()
                {
                    return false;
                }
            }
            return true;
        }
        let Some(name) = cursor.file_name() else {
            return false;
        };
        tail.push(name.to_os_string());
        let Some(parent) = cursor.parent() else {
            return false;
        };
        cursor = parent;
    }
}

/// Owns one isolated SDK child. Session handles may retain SDK client clones;
/// dropping this owner still terminates its child instead of awaiting those
/// clones. Call `stop` to await orderly shutdown before dropping it.
pub struct AssistantRuntime {
    client: Client,
    fixture: Option<std::sync::Arc<crate::copilot_fixture::Fixture>>,
}

impl AssistantRuntime {
    /// Starts transport only. Model turns require an authenticated session and
    /// an explicit send claimed by the application's execution state.
    pub async fn start(
        verified_runtime: &Path,
        state_root: &Path,
        credential: Option<String>,
    ) -> Result<Self, Failure> {
        Self::start_with_fixture(verified_runtime, state_root, credential, None).await
    }
    pub(crate) async fn start_with_fixture(
        verified_runtime: &Path,
        state_root: &Path,
        credential: Option<String>,
        fixture: Option<std::sync::Arc<crate::copilot_fixture::Fixture>>,
    ) -> Result<Self, Failure> {
        let mut options = client_options(
            verified_runtime,
            state_root,
            credential,
            std::env::vars_os().map(|(name, _)| name),
        )
        .map_err(|_| Failure::ServiceUnavailable)?;
        if let Some(fixture) = &fixture {
            options.request_handler = Some(fixture.clone());
            options.on_list_models = Some(fixture.clone());
        }
        let client = tokio::time::timeout(Duration::from_secs(45), Client::start(options))
            .await
            .map_err(|_| Failure::ServiceUnavailable)?
            .map_err(|_| Failure::ServiceUnavailable)?;
        Ok(Self { client, fixture })
    }

    /// Never silently use a different logged-in account. No model request is
    /// sent by session creation. By default the session has no advertised or
    /// approved tools; `create_session_with_tools` lets interactive chat and
    /// assistant sessions opt into `ApproveAllHandler` like Electron.
    pub async fn create_session(&self, account: &str, model: &str) -> Result<Session, Failure> {
        self.create_session_with_tools(account, model, false).await
    }

    pub async fn create_session_with_tools(
        &self,
        account: &str,
        model: &str,
        allow_tools: bool,
    ) -> Result<Session, Failure> {
        let policy = if allow_tools {
            ToolPolicy::AllowAll
        } else {
            ToolPolicy::Disabled
        };
        self.create_session_with_policy(account, model, &policy)
            .await
    }

    pub async fn create_session_with_policy(
        &self,
        account: &str,
        model: &str,
        policy: &ToolPolicy,
    ) -> Result<Session, Failure> {
        if !crate::copilot_runs::account_slug(account) {
            return Err(Failure::InvalidContext);
        }
        let mut config = session_config_with_policy(model, policy)?;
        if let Some(fixture) = &self.fixture {
            fixture.identity(account, Some(model))?;
            config.provider = Some(fixture.provider());
        }
        self.require_account(account).await?;
        match tokio::time::timeout(Duration::from_secs(30), self.client.create_session(config))
            .await
        {
            Ok(Ok(session)) => Ok(session),
            _ => {
                self.client.force_stop();
                Err(Failure::ServiceUnavailable)
            }
        }
    }

    async fn require_account(&self, account: &str) -> Result<(), Failure> {
        if let Some(fixture) = &self.fixture {
            return fixture.identity(account, None);
        }
        if !crate::copilot_runs::account_slug(account) {
            return Err(Failure::InvalidContext);
        }
        let auth = tokio::time::timeout(Duration::from_secs(10), self.client.get_auth_status())
            .await
            .map_err(|_| Failure::ServiceUnavailable)?
            .map_err(|_| Failure::ServiceUnavailable)?;
        if !auth.is_authenticated
            || !auth
                .login
                .as_ref()
                .is_some_and(|login| login.eq_ignore_ascii_case(account))
        {
            return Err(Failure::AuthenticationRequired);
        }
        Ok(())
    }

    pub async fn models(
        &self,
        account: &str,
    ) -> Result<Vec<crate::copilot_models::Model>, Failure> {
        self.require_account(account).await?;
        let models = tokio::time::timeout(Duration::from_secs(30), self.client.list_models())
            .await
            .map_err(|_| Failure::ServiceUnavailable)?
            .map_err(|_| Failure::ServiceUnavailable)?;
        crate::copilot_models::from_sdk(models)
    }

    pub async fn stop(&self) -> Result<(), Failure> {
        match tokio::time::timeout(Duration::from_secs(15), self.client.stop()).await {
            Ok(Ok(())) => Ok(()),
            _ => {
                self.client.force_stop();
                Err(Failure::ServiceUnavailable)
            }
        }
    }

    /// Cancellation and app shutdown can stop the owned process synchronously.
    /// SDK handles retained by background tasks cannot keep it running.
    pub fn force_stop(&self) {
        self.client.force_stop();
    }
}

impl Drop for AssistantRuntime {
    fn drop(&mut self) {
        self.client.force_stop();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchError {
    RuntimeUnavailable,
    InvalidStateDirectory,
    StateUnavailable,
    InvalidCredential,
}

impl std::fmt::Display for LaunchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::RuntimeUnavailable => "The packaged assistant runtime is unavailable.",
            Self::InvalidStateDirectory => "The assistant state directory must be absolute.",
            Self::StateUnavailable => {
                "The private assistant state directory could not be prepared."
            }
            Self::InvalidCredential => "The selected account credential is invalid.",
        })
    }
}

impl std::error::Error for LaunchError {}

pub(crate) fn private_directory(path: &Path) -> Result<(), LaunchError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(path)
        .map_err(|_| LaunchError::StateUnavailable)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|_| LaunchError::StateUnavailable)?;
    }
    Ok(())
}

fn same_environment_name(left: &OsStr, right: &OsStr) -> bool {
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

/// No ambient login or executable resolution. An absent credential injects an
/// empty token for health/offline qualification; it never inherits another one.
/// This function does not create a session or authorize sending a model turn.
pub fn client_options(
    verified_runtime: &Path,
    state_root: &Path,
    credential: Option<String>,
    ambient_names: impl IntoIterator<Item = OsString>,
) -> Result<ClientOptions, LaunchError> {
    if !verified_runtime.is_absolute() || !verified_runtime.is_file() {
        return Err(LaunchError::RuntimeUnavailable);
    }
    if !state_root.is_absolute() {
        return Err(LaunchError::InvalidStateDirectory);
    }
    if credential.as_ref().is_some_and(|token| {
        token.len() > 16 * 1024 || !token.bytes().all(|byte| byte.is_ascii_graphic())
    }) {
        return Err(LaunchError::InvalidCredential);
    }
    private_directory(state_root)?;
    crate::http::initialize_tls();
    let mut options = ClientOptions::default();
    options.program = CliProgram::Path(verified_runtime.to_owned());
    options.mode = ClientMode::Empty;
    options.transport = Transport::Stdio;
    options.log_level = Some(LogLevel::None);
    options.use_logged_in_user = Some(false);
    options.github_token = Some(credential.unwrap_or_default());
    options.base_directory = Some(state_root.join("state"));
    options.working_directory = state_root.join("working");
    private_directory(options.base_directory.as_ref().unwrap())?;
    private_directory(&options.working_directory)?;
    for (key, folder) in [
        ("HOME", "home"),
        ("USERPROFILE", "home"),
        ("APPDATA", "appdata"),
        ("LOCALAPPDATA", "local-appdata"),
        ("XDG_CONFIG_HOME", "xdg-config"),
        ("XDG_CACHE_HOME", "xdg-cache"),
        ("GH_CONFIG_DIR", "gh"),
    ] {
        let directory = state_root.join(folder);
        private_directory(&directory)?;
        options.env.push((key.into(), directory.into_os_string()));
    }
    for (key, value) in [
        ("COPILOT_DISABLE_KEYTAR", "1"),
        ("COPILOT_GITHUB_TELEMETRY_DISABLED", "true"),
        ("COPILOT_OTEL_ENABLED", "false"),
        (
            "OTEL_INSTRUMENTATION_GENAI_CAPTURE_MESSAGE_CONTENT",
            "false",
        ),
    ] {
        options.env.push((key.into(), value.into()));
    }
    let mut removals = BTreeSet::new();
    for name in ambient_names.into_iter().chain(
        [
            "GH_TOKEN",
            "GITHUB_TOKEN",
            "GH_ENTERPRISE_TOKEN",
            "GITHUB_ENTERPRISE_TOKEN",
            "COPILOT_GITHUB_TOKEN",
            "COPILOT_CLI_PATH",
            "COPILOT_RUNTIME_PATH",
            "COPILOT_TRANSPORT",
            "OPENAI_API_KEY",
            "ANTHROPIC_API_KEY",
            "AZURE_OPENAI_API_KEY",
            "NODE_OPTIONS",
            "NODE_PATH",
            "DEBUG",
            "RUST_LOG",
        ]
        .into_iter()
        .map(OsString::from),
    ) {
        // The SDK injects these before applying env_remove. Removing them here
        // would strip the selected token or discard the owned SDK home.
        let reserved = [
            OsStr::new("COPILOT_SDK_AUTH_TOKEN"),
            OsStr::new("COPILOT_HOME"),
        ]
        .iter()
        .any(|key| same_environment_name(&name, key))
            || options
                .env
                .iter()
                .any(|(key, _)| same_environment_name(&name, key));
        let upper = name.to_string_lossy().to_ascii_uppercase();
        let sensitive = [
            "GH_",
            "GITHUB_",
            "COPILOT_",
            "OPENAI_",
            "ANTHROPIC_",
            "AZURE_",
            "CODEX_",
            "OTEL_",
            "DYLD_",
        ]
        .iter()
        .any(|prefix| upper.starts_with(prefix))
            || matches!(
                upper.as_str(),
                "NODE_OPTIONS" | "NODE_PATH" | "DEBUG" | "RUST_LOG"
            );
        if sensitive && !reserved {
            removals.insert(name);
        }
    }
    options.env_remove = removals.into_iter().collect();
    Ok(options)
}

/// Default read-only chat session configuration with no filesystem, terminal,
/// network or custom tools (`DenyAllHandler`, empty tool list).
pub fn session_config(model: &str) -> Result<SessionConfig, Failure> {
    session_config_with_tools(model, false)
}

/// Session configuration supporting Electron's `ApproveAllHandler` tool mode when
/// `allow_tools` is enabled, or read-only `DenyAllHandler` when disabled.
pub fn session_config_with_tools(model: &str, allow_tools: bool) -> Result<SessionConfig, Failure> {
    let policy = if allow_tools {
        ToolPolicy::AllowAll
    } else {
        ToolPolicy::Disabled
    };
    session_config_with_policy(model, &policy)
}

/// Session configuration honoring an explicit [`ToolPolicy`], including
/// repository-scoped working directory and [`ScopedRepoPermissionHandler`].
pub fn session_config_with_policy(
    model: &str,
    policy: &ToolPolicy,
) -> Result<SessionConfig, Failure> {
    if model.is_empty() || model.len() > 256 || model.chars().any(char::is_control) {
        return Err(Failure::InvalidContext);
    }
    let mut config = match policy {
        ToolPolicy::Disabled => {
            let mut c = SessionConfig::default().with_permission_handler(Arc::new(DenyAllHandler));
            c.available_tools = Some(vec![]);
            c
        }
        ToolPolicy::AllowAll => {
            let mut c =
                SessionConfig::default().with_permission_handler(Arc::new(ApproveAllHandler));
            let tools = ToolSet::new()
                .add_builtin("*")
                .and_then(|set| set.add_mcp("*"))
                .and_then(|set| set.add_custom("*"))
                .map_err(|_| Failure::InvalidContext)?
                .into_vec();
            c.available_tools = Some(tools);
            c
        }
        ToolPolicy::ScopedRepo {
            repo_root,
            read_only,
        } => {
            let canonical =
                std::fs::canonicalize(repo_root).map_err(|_| Failure::InvalidContext)?;
            if !canonical.is_dir() {
                return Err(Failure::InvalidContext);
            }
            let mut c = SessionConfig::default().with_permission_handler(Arc::new(
                ScopedRepoPermissionHandler::new(canonical.clone(), *read_only),
            ));
            c.working_directory = Some(canonical);
            let tools = ToolSet::new()
                .add_builtin("*")
                .map_err(|_| Failure::InvalidContext)?
                .into_vec();
            c.available_tools = Some(tools);
            c
        }
    };
    config.model = Some(model.to_owned());
    config.allowed_models = Some(vec![model.to_owned()]);
    config.streaming = Some(true);
    Ok(config)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventAction {
    Ignored,
    Changed,
    Finished,
    AbortRequired,
}

/// Translate SDK events without exposing raw event/error bodies to logs or UI.
/// A dedicated session subscription belongs to one captured execution key.
/// Receive errors and lag must separately fail the execution and stop the turn.
pub fn apply_event(execution: &mut Execution, key: RunKey, event: &SessionEvent) -> EventAction {
    if execution.key() != key || event.agent_id.is_some() {
        return EventAction::Ignored;
    }
    let changed = match event.event_type.as_str() {
        "assistant.message_delta" | "assistant.message" => {
            if !matches!(execution.phase(), Phase::Sending | Phase::Streaming) {
                return EventAction::Ignored;
            }
            let field = if event.event_type == "assistant.message_delta" {
                "deltaContent"
            } else {
                "content"
            };
            let (Some(id), Some(text)) =
                (event.data["messageId"].as_str(), event.data[field].as_str())
            else {
                execution.failed(key, Failure::IncompleteStream);
                return EventAction::AbortRequired;
            };
            if event.event_type == "assistant.message_delta" {
                execution.delta(key, id, text)
            } else {
                execution.final_message(key, id, text)
            }
        }
        "session.idle" => execution.idle(key),
        "session.error" => execution.failed(key, Failure::ServiceUnavailable),
        _ => return EventAction::Ignored,
    };
    match execution.phase() {
        Phase::Failed if changed || execution.failure().is_some() => EventAction::AbortRequired,
        Phase::Completed | Phase::AwaitingPersistence | Phase::Cancelled if changed => {
            EventAction::Finished
        }
        _ if changed => EventAction::Changed,
        _ => EventAction::Ignored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copilot_runs::Context;
    use serde_json::json;

    #[test]
    fn loader_overrides_cannot_reach_the_isolated_sdk_process() {
        let root = tempfile::tempdir().unwrap();
        let names = [
            "DYLD_PRINT_LIBRARIES",
            "DYLD_PRINT_APIS",
            "DYLD_INSERT_LIBRARIES",
            "DYLD_LIBRARY_PATH",
        ];
        let options = client_options(
            &std::env::current_exe().unwrap(),
            root.path(),
            None,
            names.into_iter().map(OsString::from),
        )
        .unwrap();
        for name in names {
            assert!(options.env_remove.contains(&OsString::from(name)), "{name}");
        }
        assert!(!options.env_remove.contains(&OsString::from("COPILOT_HOME")));
        assert!(
            !options
                .env_remove
                .contains(&OsString::from("COPILOT_SDK_AUTH_TOKEN"))
        );
    }

    fn execution() -> Execution {
        let mut execution = Execution::new(
            Context {
                account: "synthetic-account".into(),
                model: "gpt-4.1".into(),
                review: None,
            },
            "synthetic prompt".into(),
            false,
        )
        .unwrap();
        execution.begin_send().unwrap();
        execution
    }

    fn event(kind: &str, data: serde_json::Value) -> SessionEvent {
        serde_json::from_value(json!({"id":"synthetic-event", "timestamp":"2026-10-16T13:00:00Z", "type":kind, "data":data})).unwrap()
    }

    #[test]
    fn malformed_delta_retains_partial_and_requires_abort() {
        let mut run = execution();
        let key = run.key();
        assert!(run.delta(key, "message-1", "private partial"));
        assert_eq!(
            apply_event(
                &mut run,
                key,
                &event(
                    "assistant.message_delta",
                    json!({"deltaContent":"missing identity"})
                )
            ),
            EventAction::AbortRequired
        );
        assert_eq!(run.failure(), Some(Failure::IncompleteStream));
        assert_eq!(run.output(), "private partial");
        assert!(run.begin_send().is_err());
    }

    #[test]
    fn stale_keys_and_subagent_output_cannot_change_the_answer() {
        let mut run = execution();
        let key = run.key();
        let other = execution().key();
        let mut message = event(
            "assistant.message",
            json!({"messageId":"message-1", "content":"foreign output"}),
        );
        assert_eq!(apply_event(&mut run, other, &message), EventAction::Ignored);
        message.agent_id = Some("nested-agent".into());
        assert_eq!(apply_event(&mut run, key, &message), EventAction::Ignored);
        assert_eq!(run.output(), "");
        assert_eq!(run.phase(), Phase::Sending);
    }

    #[test]
    fn idle_cannot_complete_a_truncated_response() {
        let mut run = execution();
        let key = run.key();
        assert!(run.delta(key, "message-1", "partial"));
        assert_eq!(
            apply_event(&mut run, key, &event("session.idle", json!({}))),
            EventAction::AbortRequired
        );
        assert_eq!(run.phase(), Phase::Failed);
        assert_eq!(run.output(), "partial");
    }

    #[test]
    fn raw_service_error_becomes_static_failure_without_replay() {
        let mut run = execution();
        let key = run.key();
        assert_eq!(
            apply_event(
                &mut run,
                key,
                &event(
                    "session.error",
                    json!({"message":"private-provider-secret"})
                )
            ),
            EventAction::AbortRequired
        );
        assert_eq!(run.failure(), Some(Failure::ServiceUnavailable));
        assert!(
            !run.failure()
                .unwrap()
                .to_string()
                .contains("private-provider-secret")
        );
        assert!(run.begin_send().is_err());
    }

    #[test]
    fn rejects_invalid_models_before_session_creation() {
        for invalid in ["", "gpt\nsecret", &"x".repeat(257)] {
            assert!(matches!(
                session_config(invalid),
                Err(Failure::InvalidContext)
            ));
        }
        let config = session_config("gpt-4.1").unwrap();
        assert_eq!(config.available_tools, Some(vec![]));
        assert_eq!(config.allowed_models, Some(vec!["gpt-4.1".to_owned()]));
        assert_eq!(config.streaming, Some(true));
    }

    #[test]
    fn scoped_repo_policy_pins_working_directory_and_enforces_containment() {
        use github_copilot_sdk::types::PermissionDecision;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let in_file = root.path().join("README.md");
        let out_file = outside.path().join("secret.txt");
        std::fs::write(&in_file, "ok").unwrap();
        std::fs::write(&out_file, "nope").unwrap();

        let cfg = session_config_with_policy(
            "gpt-4.1",
            &ToolPolicy::ScopedRepo {
                repo_root: root.path().to_path_buf(),
                read_only: true,
            },
        )
        .unwrap();
        assert_eq!(
            cfg.working_directory,
            Some(std::fs::canonicalize(root.path()).unwrap())
        );
        // ClientMode::Empty requires an explicit source-qualified available_tools list.
        assert_eq!(cfg.available_tools, Some(vec!["builtin:*".to_owned()]));
        let allow_all_cfg = session_config_with_policy("gpt-4.1", &ToolPolicy::AllowAll).unwrap();
        assert_eq!(
            allow_all_cfg.available_tools,
            Some(vec![
                "builtin:*".to_owned(),
                "mcp:*".to_owned(),
                "custom:*".to_owned()
            ])
        );

        // Non-existent repo root is rejected.
        assert!(matches!(
            session_config_with_policy(
                "gpt-4.1",
                &ToolPolicy::ScopedRepo {
                    repo_root: root.path().join("does-not-exist"),
                    read_only: true,
                }
            ),
            Err(Failure::InvalidContext)
        ));

        let canon_root = std::fs::canonicalize(root.path()).unwrap();
        let ro = ScopedRepoPermissionHandler::new(canon_root.clone(), true);
        let rw = ScopedRepoPermissionHandler::new(canon_root, false);

        let is_approved = |res: PermissionResult| {
            matches!(
                res,
                PermissionResult::Decision {
                    decision: PermissionDecision::ApproveOnce(_),
                    ..
                }
            )
        };
        let req = |kind: PermissionRequestKind, extra: serde_json::Value| PermissionRequestData {
            kind: Some(kind),
            extra,
            ..Default::default()
        };

        // Read-only (PR review): uses SDK PermissionRequestRead (`path`, `resolvedPath`).
        assert!(is_approved(ro.evaluate(&req(
            PermissionRequestKind::Read,
            json!({"permissionRequest": {"path": "README.md", "resolvedPath": in_file.to_string_lossy()}})
        ))));
        assert!(!is_approved(ro.evaluate(&req(
            PermissionRequestKind::Read,
            json!({"permissionRequest": {"path": out_file.to_string_lossy()}})
        ))));
        assert!(!is_approved(ro.evaluate(&req(
            PermissionRequestKind::Read,
            json!({"permissionRequest": {"path": "../secret.txt"}})
        ))));
        assert!(!is_approved(ro.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": "README.md"}})
        ))));
        assert!(!is_approved(ro.evaluate(&req(
            PermissionRequestKind::Shell,
            json!({"permissionRequest": {"fullCommandText": "git status", "possiblePaths": [], "possibleUrls": []}})
        ))));
        // Managed policy (top-level or nested) and sandbox bypass always block auto-approval.
        let mut managed = req(
            PermissionRequestKind::Read,
            json!({"permissionRequest": {"path": "README.md"}}),
        );
        managed.managed_approval_required = Some(true);
        assert!(!is_approved(ro.evaluate(&managed)));
        assert!(!is_approved(ro.evaluate(&req(
            PermissionRequestKind::Read,
            json!({"permissionRequest": {"path": "README.md", "managedApprovalRequired": true}})
        ))));
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": "src/new.rs", "requestSandboxBypass": true}})
        ))));

        // Read-write (Crew): uses SDK PermissionRequestWrite (`fileName`, `resolvedPath`), denies Shell.
        assert!(is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": "src/new_file.rs"}})
        ))));
        // Non-verbatim ordinary absolute path for a new file (common on Windows) must also be approved.
        let abs_new = root.path().join("src").join("abs_new_file.rs");
        let abs_new_str = abs_new.to_string_lossy().to_string();
        let plain_abs_new = abs_new_str.strip_prefix(r"\\?\").unwrap_or(&abs_new_str);
        assert!(is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": plain_abs_new}})
        ))));
        assert!(is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": "README.md", "resolvedPath": in_file.to_string_lossy()}})
        ))));
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": out_file.to_string_lossy()}})
        ))));
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({"permissionRequest": {"fileName": "README.md", "resolvedPath": out_file.to_string_lossy()}})
        ))));
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Shell,
            json!({"permissionRequest": {"fullCommandText": "cat ~/.ssh/id_rsa", "possiblePaths": [], "possibleUrls": []}})
        ))));
        // Writes inside `.git` (config, hooks, case/trailing-dot variants) are always denied.
        for git_target in [
            ".git/config",
            ".git/hooks/pre-commit",
            ".GIT/config",
            ".git./config",
            "sub/.git/config",
        ] {
            assert!(
                !is_approved(rw.evaluate(&req(
                    PermissionRequestKind::Write,
                    json!({"permissionRequest": {"fileName": git_target}})
                ))),
                "expected write to {git_target} to be denied"
            );
        }
        // Move/rename edits in `fileEdits` must validate BOTH `before.path` and `after.path`.
        let in_dest = root.path().join("moved.md");
        assert!(is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({
                "permissionRequest": {
                    "fileName": "README.md",
                    "fileEdits": [{
                        "before": {"path": in_file.to_string_lossy()},
                        "after": {"path": in_dest.to_string_lossy()}
                    }]
                }
            })
        ))));
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({
                "permissionRequest": {
                    "fileName": "README.md",
                    "fileEdits": [{
                        "before": {"path": in_file.to_string_lossy()},
                        "after": {"path": out_file.to_string_lossy()}
                    }]
                }
            })
        ))));
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({
                "permissionRequest": {
                    "fileName": "README.md",
                    "fileEdits": [{
                        "before": {"path": out_file.to_string_lossy()},
                        "after": {"path": in_dest.to_string_lossy()}
                    }]
                }
            })
        ))));
        let git_hook = root.path().join(".git").join("hooks").join("pre-commit");
        assert!(!is_approved(rw.evaluate(&req(
            PermissionRequestKind::Write,
            json!({
                "permissionRequest": {
                    "fileName": "README.md",
                    "fileEdits": [{
                        "before": {"path": in_file.to_string_lossy()},
                        "after": {"path": git_hook.to_string_lossy()}
                    }]
                }
            })
        ))));
        // Dangling symlink pointing outside the repo must be rejected on write.
        let dangling = root.path().join("escape-link");
        let outside_missing = outside.path().join("created-outside.txt");
        #[cfg(unix)]
        let linked = std::os::unix::fs::symlink(&outside_missing, &dangling).is_ok();
        #[cfg(windows)]
        let linked = std::os::windows::fs::symlink_file(&outside_missing, &dangling).is_ok();
        if linked {
            assert!(!is_approved(rw.evaluate(&req(
                PermissionRequestKind::Write,
                json!({"permissionRequest": {"fileName": "escape-link"}})
            ))));
        }
    }

    #[test]
    fn resolve_account_repo_path_rejects_traversal_and_matches_configured_root() {
        let base_a = tempfile::tempdir().unwrap();
        let base_b = tempfile::tempdir().unwrap();
        let repo_a = base_a.path().join("hs-buddy");
        let repo_b = base_b.path().join("hs-buddy");
        std::fs::create_dir(&repo_a).unwrap();
        std::fs::create_dir(&repo_b).unwrap();
        let mut cfg = crate::config::AppConfig::default();
        cfg.github.accounts = vec![
            crate::config::GitHubAccount {
                username: "HemSoft".into(),
                org: "org-a".into(),
                repo_root: Some(base_a.path().to_string_lossy().into_owned()),
                usage_provider: None,
                extra: Default::default(),
            },
            crate::config::GitHubAccount {
                username: "HemSoft".into(),
                org: "org-b".into(),
                repo_root: Some(base_b.path().to_string_lossy().into_owned()),
                usage_provider: None,
                extra: Default::default(),
            },
        ];
        // Shared username across two orgs must resolve the PR owner's org root.
        let resolved_b =
            resolve_account_repo_path(&cfg, "HemSoft", Some("org-b"), "hs-buddy").unwrap();
        assert_eq!(resolved_b, std::fs::canonicalize(&repo_b).unwrap());
        assert!(resolve_account_repo_path(&cfg, "HemSoft", Some("org-c"), "hs-buddy").is_none());
        assert!(resolve_account_repo_path(&cfg, "HemSoft", None, "../escape").is_none());
        assert!(resolve_account_repo_path(&cfg, "HemSoft", None, "sub/dir").is_none());
        assert!(resolve_account_repo_path(&cfg, "HemSoft", None, "missing-repo").is_none());
    }
}
