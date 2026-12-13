//! Repository binding for Ralph loops launched from GitHub handoffs.
//!
//! A loop launched from a GitHub pull request or issue carries the repository's immutable
//! numeric GitHub ID (`GitHubBinding`). Preparation resolves the current canonical
//! `owner/repo` and default branch from GitHub within a bounded deadline and without
//! holding the Ralph store lock. The detached host then creates a Buddy-owned,
//! independent Git repository inside the private run folder using a cleared, allowlisted
//! environment, empty system/global Git config, controlled HTTPS transport, and Buddy's
//! path-restricted `--ralph-git-credential` helper so local checkout Git/SSH/environment
//! configuration cannot redirect fetches or pushes.
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use super::launch::{Tools, valid_branch};
use crate::github::RepositoryRef;

/// Marks a Ralph loop process tree as bound to an immutable GitHub repository ID.
pub const BOUND_MODE_VARIABLE: &str = "RALPH_BOUND_MODE";
/// The immutable numeric GitHub repository ID for a bound run.
pub const BOUND_REPO_ID_VARIABLE: &str = "RALPH_GITHUB_REPOSITORY_ID";
/// The canonical `owner/repo` slug resolved from [`BOUND_REPO_ID_VARIABLE`].
pub const BOUND_REPO_VARIABLE: &str = "RALPH_GITHUB_REPOSITORY";
/// Path to a recovery marker written inside a bound run's folder when local commits could
/// not be published, exempting that run from auto-pruning.
pub const BOUND_UNPUBLISHED_MARKER_VARIABLE: &str = "RALPH_UNPUBLISHED_MARKER";
/// Filename of the recovery marker inside a bound run's folder.
pub const UNPUBLISHED_MARKER_FILE: &str = "unpublished-commits";

/// Total wall-clock budget for GitHub authentication and repository ID verification.
pub const LOOKUP_DEADLINE: Duration = Duration::from_secs(15);
/// Budget for reading local commit author/committer identity from Git config.
const IDENTITY_DEADLINE: Duration = Duration::from_secs(5);
/// Maximum bytes accepted from `gh api repositories/<id>` stdout.
const MAX_API_BYTES: usize = 256 * 1024;
/// Maximum bytes accepted from `gh auth token` or `git config` stdout.
const MAX_SMALL_OUTPUT: usize = 8 * 1024;
/// Maximum bytes read from stdin in `--ralph-git-credential`.
const MAX_CREDENTIAL_INPUT: usize = 4 * 1024;
/// Maximum byte length of preserved `user.name` or `user.email`.
const MAX_IDENTITY_FIELD: usize = 256;

/// Persisted immutable GitHub repository identity attached to a handoff and its retries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubBinding {
    /// GitHub's numeric repository ID (`databaseId` in GraphQL / `id` in REST).
    /// Sole persisted authority across renames, transfers, and retries.
    pub repository_id: u64,
    /// `owner/repo` observed when the handoff was created, used only for display.
    pub display_slug: String,
}

impl GitHubBinding {
    pub fn new(repository_id: u64, display_slug: impl Into<String>) -> Result<Self, BindingError> {
        let binding = Self {
            repository_id,
            display_slug: display_slug.into(),
        };
        binding.validate()?;
        Ok(binding)
    }

    pub fn validate(&self) -> Result<(), BindingError> {
        if self.repository_id == 0 || RepositoryRef::parse(&self.display_slug).is_err() {
            return Err(BindingError::MissingIdentity);
        }
        Ok(())
    }
}

/// Validated commit author/committer identity copied safely into a bound run's environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitIdentity {
    pub name: String,
    pub email: String,
}

impl CommitIdentity {
    pub fn new(name: &str, email: &str) -> Option<Self> {
        let name = clean_identity_field(name)?;
        let email = clean_identity_field(email)?;
        Some(Self { name, email })
    }
}

fn clean_identity_field(value: &str) -> Option<String> {
    if value.chars().any(char::is_control) {
        return None;
    }
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_IDENTITY_FIELD {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Non-secret resolved binding metadata stored in [`super::launch::Plan`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BoundPlan {
    pub repository_id: u64,
    pub canonical_slug: String,
    pub default_branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_identity: Option<CommitIdentity>,
    /// Leave the isolated clone on a detached HEAD (used by `ralph-pr.ps1` so even a PR
    /// whose head branch is the default branch can be checked out into its own worktree).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub detach_head: bool,
}

impl BoundPlan {
    /// Derives the controlled HTTPS remote URL strictly from the validated canonical slug.
    pub fn https_url(&self) -> Result<String, BindingError> {
        if self.repository_id == 0 || RepositoryRef::parse(&self.canonical_slug).is_err() {
            return Err(BindingError::InvalidRepository);
        }
        Ok(format!("https://github.com/{}.git", self.canonical_slug))
    }
}

/// Fixed, sanitized refusal errors for bound launches.
///
/// Every variant renders a static message and never interpolates URLs, credentials,
/// raw Git/gh stderr, or local configuration values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BindingError {
    MissingIdentity,
    AuthenticationUnavailable,
    LookupTimedOut,
    LookupFailed,
    IdentityMismatch,
    InvalidRepository,
    UnsupportedGitVersion,
    WorkspaceFailed,
    RefreshFailed,
}

impl BindingError {
    pub const fn message(self) -> &'static str {
        match self {
            Self::MissingIdentity => {
                "This GitHub launch is missing its repository identity. Open the pull request or issue again and retry."
            }
            Self::AuthenticationUnavailable => {
                "GitHub authentication is unavailable for this launch. Run gh auth login, then try again."
            }
            Self::LookupTimedOut => "GitHub repository verification timed out. Try again.",
            Self::LookupFailed => {
                "GitHub could not verify the repository for this launch. Check your network and repository access, then try again."
            }
            Self::IdentityMismatch => {
                "GitHub returned an unexpected repository identity for this launch."
            }
            Self::InvalidRepository => {
                "GitHub returned an invalid repository name or default branch for this launch."
            }
            Self::UnsupportedGitVersion => {
                "Git 2.32 or later is required for bound GitHub loops. Update Git, then try again."
            }
            Self::WorkspaceFailed => {
                "The isolated workspace for this bound loop could not be prepared."
            }
            Self::RefreshFailed => {
                "The bound repository could not be updated before the next cycle."
            }
        }
    }
}

impl fmt::Display for BindingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for BindingError {}

impl From<BindingError> for String {
    fn from(value: BindingError) -> Self {
        value.message().to_owned()
    }
}

/// Result of resolving a persisted [`GitHubBinding`] against GitHub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRepository {
    pub repository_id: u64,
    pub canonical_slug: String,
    pub default_branch: String,
}

#[derive(Debug, PartialEq, Eq)]
enum BoundedError {
    TimedOut,
    Oversized,
    Failed,
}

/// OS runtime and non-Git toolchain variables preserved when building a clean bound
/// environment. Deliberately excludes all `GIT_*`, `SSH_*`, `GH_*`, `GITHUB_*`,
/// `RALPH_*`, proxy, TLS override, and `BUDDY_RALPH_SCRIPTS_DIR` variables.
#[cfg(unix)]
const SAFE_BASE_VARS: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TERM",
    "LANG",
    "LC_ALL",
    "LC_CTYPE",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
    "DBUS_SESSION_BUS_ADDRESS",
    "COPILOT_GITHUB_TOKEN",
    "OPENROUTER_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "DOTNET_ROOT",
    "GOPATH",
    "NVM_DIR",
    "VOLTA_HOME",
    "BUN_INSTALL",
    "FNM_DIR",
    "PYENV_ROOT",
    "ASDF_DIR",
    "MISE_DATA_DIR",
    "UV_CACHE_DIR",
];

#[cfg(windows)]
const SAFE_BASE_VARS: &[&str] = &[
    "SystemRoot",
    "WINDIR",
    "COMSPEC",
    "PATHEXT",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "APPDATA",
    "LOCALAPPDATA",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "CommonProgramFiles",
    "CommonProgramFiles(x86)",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "OS",
    "COMPUTERNAME",
    "USERNAME",
    "USERDOMAIN",
    "COPILOT_GITHUB_TOKEN",
    "OPENROUTER_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GEMINI_API_KEY",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "DOTNET_ROOT",
    "GOPATH",
    "VOLTA_HOME",
    "BUN_INSTALL",
];

/// Copies only the allowlisted runtime environment variables from the current process.
/// Filters `vars_os()` first so unrelated non-UTF-8 Unix variables never panic.
pub fn safe_base_environment() -> Vec<(String, String)> {
    safe_base_environment_from(std::env::vars_os())
}

fn safe_base_environment_from(
    source: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(String, String)> {
    let mut kept = Vec::new();
    for (raw_key, raw_value) in source {
        let Some(key) = raw_key.to_str() else {
            continue;
        };
        let allowed = SAFE_BASE_VARS.iter().any(|candidate| {
            if cfg!(windows) {
                candidate.eq_ignore_ascii_case(key)
            } else {
                *candidate == key
            }
        });
        if !allowed {
            continue;
        }
        if let Ok(value) = raw_value.into_string() {
            kept.push((key.to_owned(), value));
        }
    }
    kept
}

/// Absolute path to Buddy's private empty hooks directory passed to bound scripts.
pub const BOUND_HOOKS_PATH_VARIABLE: &str = "RALPH_GIT_HOOKS_PATH";

/// The inert SSH command set as defense-in-depth in bound mode.
pub const DISABLED_SSH_COMMAND: &str = if cfg!(windows) {
    "cmd /c exit 1"
} else {
    "false"
};

/// Builds the full clean environment for bound Git commands and bound Ralph loops.
/// Caller runs with `Command::env_clear()` (or `Start { clear_env: true, .. }`).
pub fn bound_process_environment(
    bound: &BoundPlan,
    paths: &IsolatedPaths,
    account: Option<&str>,
    token: &str,
) -> Vec<(String, String)> {
    let mut env = safe_base_environment();
    env.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    env.push((
        "GIT_CONFIG_GLOBAL".into(),
        paths.empty_global_config.to_string_lossy().into_owned(),
    ));
    env.push((
        BOUND_HOOKS_PATH_VARIABLE.into(),
        paths.empty_hooks.to_string_lossy().into_owned(),
    ));
    env.push((
        BOUND_UNPUBLISHED_MARKER_VARIABLE.into(),
        paths.unpublished_marker.to_string_lossy().into_owned(),
    ));
    env.push(("GIT_TERMINAL_PROMPT".into(), "0".into()));
    env.push(("GIT_SSH_COMMAND".into(), DISABLED_SSH_COMMAND.into()));
    env.push(("GH_HOST".into(), "github.com".into()));
    env.push(("GH_PROMPT_DISABLED".into(), "1".into()));
    env.push(("GH_TOKEN".into(), token.to_owned()));
    env.push(("GITHUB_TOKEN".into(), token.to_owned()));
    env.push((BOUND_MODE_VARIABLE.into(), "1".into()));
    env.push((
        BOUND_REPO_ID_VARIABLE.into(),
        bound.repository_id.to_string(),
    ));
    env.push((BOUND_REPO_VARIABLE.into(), bound.canonical_slug.clone()));
    env.push((
        "RALPH_GH_ACCOUNT".into(),
        account.unwrap_or("bound").to_owned(),
    ));
    if let Some(identity) = &bound.commit_identity {
        env.push(("GIT_AUTHOR_NAME".into(), identity.name.clone()));
        env.push(("GIT_AUTHOR_EMAIL".into(), identity.email.clone()));
        env.push(("GIT_COMMITTER_NAME".into(), identity.name.clone()));
        env.push(("GIT_COMMITTER_EMAIL".into(), identity.email.clone()));
    }
    env
}

/// Runs a subprocess with concurrent bounded pipe draining, process-tree termination on
/// timeout, and no raw stderr propagation.
fn run_bounded(
    mut command: Command,
    deadline: Instant,
    max_stdout: usize,
) -> Result<Vec<u8>, BoundedError> {
    if Instant::now() >= deadline {
        return Err(BoundedError::TimedOut);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(
            windows_sys::Win32::System::Threading::CREATE_NO_WINDOW
                | windows_sys::Win32::System::Threading::CREATE_NEW_PROCESS_GROUP,
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() >= 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
    }
    let mut child = command.spawn().map_err(|_| BoundedError::Failed)?;
    #[cfg(windows)]
    let job = match crate::terminal::ownership::HostJob::assign(&child) {
        Ok(job) => job,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(BoundedError::Failed);
        }
    };

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (stdout_tx, stdout_rx) = mpsc::channel();
    if let Some(mut reader) = stdout {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 4096];
            let mut oversized = false;
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => {
                        if !oversized {
                            if buf.len().saturating_add(n) > max_stdout {
                                oversized = true;
                                buf.clear();
                            } else {
                                buf.extend_from_slice(&chunk[..n]);
                            }
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = stdout_tx.send((buf, oversized));
        });
    } else {
        let _ = stdout_tx.send((Vec::new(), false));
    }
    if let Some(mut reader) = stderr {
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
    }

    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {}
            Err(_) => break None,
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            #[cfg(windows)]
            {
                let _ = job.terminate_and_wait(Duration::from_secs(2));
            }
            terminate_tree(&mut child);
            #[cfg(windows)]
            drop(job);
            return Err(BoundedError::TimedOut);
        };
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    };

    #[cfg(windows)]
    drop(job);

    let Some(status) = status else {
        terminate_tree(&mut child);
        return Err(BoundedError::Failed);
    };
    if !status.success() {
        return Err(BoundedError::Failed);
    }
    let drain_wait = deadline
        .checked_duration_since(Instant::now())
        .unwrap_or(Duration::ZERO)
        .min(Duration::from_millis(500));
    match stdout_rx.recv_timeout(drain_wait) {
        Ok((bytes, false)) => Ok(bytes),
        Ok((_, true)) => Err(BoundedError::Oversized),
        Err(_) => {
            terminate_tree(&mut child);
            Err(BoundedError::TimedOut)
        }
    }
}

fn terminate_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        let pid = child.id() as libc::pid_t;
        if pid > 0 {
            // Child ran setsid(), so -pid targets its entire process group.
            unsafe {
                libc::killpg(pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Resolves the GitHub token for `account` (or the active github.com account when `None`)
/// in a clean environment within `deadline`.
pub fn resolve_account_token_bounded(
    gh: &Path,
    path: &OsStr,
    account: Option<&str>,
    deadline: Instant,
) -> Result<String, BindingError> {
    let mut command = Command::new(gh);
    command
        .env_clear()
        .envs(safe_base_environment())
        .env("PATH", path)
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .args(["auth", "token", "--hostname", "github.com"]);
    if let Some(account) = account {
        command.args(["--user", account]);
    }
    let bytes = run_bounded(command, deadline, MAX_SMALL_OUTPUT).map_err(|error| match error {
        BoundedError::TimedOut => BindingError::LookupTimedOut,
        BoundedError::Oversized | BoundedError::Failed => BindingError::AuthenticationUnavailable,
    })?;
    let token = String::from_utf8_lossy(&bytes).trim().to_owned();
    if token.is_empty() || token.chars().any(char::is_control) {
        return Err(BindingError::AuthenticationUnavailable);
    }
    Ok(token)
}

/// Resolves `binding.repository_id` directly against `github.com` as `account` within
/// `deadline`, returning both the verified repository metadata and the freshly obtained
/// account token (kept in memory only).
pub fn resolve_bound_repository_with_token(
    tools: &Tools,
    binding: &GitHubBinding,
    account: Option<&str>,
    deadline: Instant,
) -> Result<(ResolvedRepository, String), BindingError> {
    binding.validate()?;
    let token = resolve_account_token_bounded(&tools.gh, &tools.path, account, deadline)?;
    let mut command = Command::new(&tools.gh);
    command
        .env_clear()
        .envs(safe_base_environment())
        .env("PATH", &tools.path)
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_TOKEN", &token)
        .env("GITHUB_TOKEN", &token)
        .args([
            "api",
            "--hostname",
            "github.com",
            &format!("repositories/{}", binding.repository_id),
        ]);
    let bytes = run_bounded(command, deadline, MAX_API_BYTES).map_err(|error| match error {
        BoundedError::TimedOut => BindingError::LookupTimedOut,
        BoundedError::Oversized | BoundedError::Failed => BindingError::LookupFailed,
    })?;
    let resolved = parse_repository_response(&bytes, binding.repository_id)?;
    Ok((resolved, token))
}

/// Resolves `binding.repository_id` directly against `github.com` as `account` within
/// `deadline`, verifying the returned numeric ID, canonical `full_name`, and default branch.
pub fn resolve_bound_repository(
    tools: &Tools,
    binding: &GitHubBinding,
    account: Option<&str>,
    deadline: Instant,
) -> Result<ResolvedRepository, BindingError> {
    resolve_bound_repository_with_token(tools, binding, account, deadline)
        .map(|(resolved, _)| resolved)
}

fn parse_repository_response(
    bytes: &[u8],
    expected_id: u64,
) -> Result<ResolvedRepository, BindingError> {
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| BindingError::LookupFailed)?;
    let returned_id = value["id"].as_u64().ok_or(BindingError::IdentityMismatch)?;
    if returned_id != expected_id {
        return Err(BindingError::IdentityMismatch);
    }
    let full_name = value["full_name"]
        .as_str()
        .ok_or(BindingError::InvalidRepository)?;
    if RepositoryRef::parse(full_name).is_err() {
        return Err(BindingError::InvalidRepository);
    }
    let default_branch = value["default_branch"]
        .as_str()
        .ok_or(BindingError::InvalidRepository)?;
    if !valid_branch(default_branch) {
        return Err(BindingError::InvalidRepository);
    }
    Ok(ResolvedRepository {
        repository_id: returned_id,
        canonical_slug: full_name.to_owned(),
        default_branch: default_branch.to_owned(),
    })
}

/// Parses `git --version` output (e.g. `git version 2.47.1.windows.2`) into `(major, minor)`.
pub(crate) fn parse_git_version(output: &str) -> Option<(u32, u32)> {
    let token = output
        .split_whitespace()
        .find(|part| part.chars().next().is_some_and(|c| c.is_ascii_digit()))?;
    let mut parts = token.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor))
}

/// Verifies the discovered Git binary is 2.32 or newer so `GIT_CONFIG_GLOBAL` is honored
/// and global `insteadOf` / `pushInsteadOf` rewrites cannot leak into bound operations.
pub fn verify_git_version_for_binding(
    tools: &Tools,
    deadline: Instant,
) -> Result<(), BindingError> {
    let mut command = Command::new(&tools.git);
    command
        .env_clear()
        .envs(safe_base_environment())
        .env("PATH", &tools.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .arg("--version");
    let bytes = run_bounded(command, deadline, MAX_SMALL_OUTPUT).map_err(|error| match error {
        BoundedError::TimedOut => BindingError::LookupTimedOut,
        BoundedError::Oversized | BoundedError::Failed => BindingError::UnsupportedGitVersion,
    })?;
    let version = parse_git_version(&String::from_utf8_lossy(&bytes))
        .ok_or(BindingError::UnsupportedGitVersion)?;
    if version.0 > 2 || (version.0 == 2 && version.1 >= 32) {
        Ok(())
    } else {
        Err(BindingError::UnsupportedGitVersion)
    }
}

/// Optionally resolves the shared Git common directory of `checkout` within a bounded
/// deadline and clean environment, for local concurrency bookkeeping on bound launches.
/// Returns `None` if `checkout` is missing, not a Git repository, or times out.
pub fn verify_repository_bounded(checkout: &Path, tools: &Tools) -> Option<PathBuf> {
    if !checkout.is_dir() {
        return None;
    }
    let deadline = Instant::now() + IDENTITY_DEADLINE;
    let mut command = Command::new(&tools.git);
    command
        .env_clear()
        .envs(safe_base_environment())
        .env("PATH", &tools.path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(checkout)
        .args(["rev-parse", "--show-toplevel", "--git-common-dir"]);
    let bytes = run_bounded(command, deadline, MAX_SMALL_OUTPUT).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let common = text.lines().nth(1)?.trim();
    if common.is_empty() {
        return None;
    }
    let common_path = checkout.join(common);
    Some(common_path.canonicalize().unwrap_or(common_path))
}

/// Reads effective `user.name` and `user.email` from `checkout` (or user global config if
/// `checkout` is `None`), without passing credentials or returning raw config on errors.
/// Falls back to `<account>` / `<account>@users.noreply.github.com` when local config lacks one.
pub fn read_commit_identity(
    tools: &Tools,
    checkout: Option<&Path>,
    account: Option<&str>,
) -> Option<CommitIdentity> {
    let deadline = Instant::now() + IDENTITY_DEADLINE;
    let dir = checkout
        .filter(|path| path.is_dir())
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    let read_key = |key: &str| -> Option<String> {
        let mut command = Command::new(&tools.git);
        command
            .current_dir(&dir)
            .env("PATH", &tools.path)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .args(["config", "--get", key]);
        let bytes = run_bounded(command, deadline, MAX_SMALL_OUTPUT).ok()?;
        let raw = String::from_utf8_lossy(&bytes);
        let single_line = raw
            .strip_suffix("\r\n")
            .or_else(|| raw.strip_suffix('\n'))
            .unwrap_or(&raw);
        clean_identity_field(single_line)
    };
    let name = read_key("user.name");
    let email = read_key("user.email");
    if let (Some(name), Some(email)) = (name, email) {
        return Some(CommitIdentity { name, email });
    }
    account
        .filter(|login| crate::gh::is_valid_slug(login))
        .and_then(|login| CommitIdentity::new(login, &format!("{login}@users.noreply.github.com")))
}

/// Formats `executable` for Git's `!<command>` credential helper invocation on Unix and Windows.
pub fn git_credential_helper_value(executable: &Path) -> Result<String, BindingError> {
    let raw = executable.to_str().ok_or(BindingError::WorkspaceFailed)?;
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(BindingError::WorkspaceFailed);
    }
    let normalized = if cfg!(windows) {
        raw.replace('\\', "/")
    } else {
        raw.to_owned()
    };
    let escaped = normalized.replace('\'', "'\\''");
    Ok(format!("!'{escaped}' --ralph-git-credential"))
}

/// Implements `buddy --ralph-git-credential <get|store|erase>`.
///
/// Only answers `get` for `https://github.com/<RALPH_GITHUB_REPOSITORY>` (with optional
/// `.git` suffix), using `GH_TOKEN` from the process environment. `store` and `erase` are
/// no-ops so credentials are never persisted.
pub fn run_ralph_git_credential(action: &str) -> i32 {
    if matches!(action, "store" | "erase") {
        return 0;
    }
    if action != "get" {
        return 1;
    }
    let mut input = Vec::new();
    let mut handle = io::stdin().take((MAX_CREDENTIAL_INPUT + 1) as u64);
    if handle.read_to_end(&mut input).is_err() || input.len() > MAX_CREDENTIAL_INPUT {
        return 1;
    }
    let text = String::from_utf8_lossy(&input);
    let expected_repo = std::env::var(BOUND_REPO_VARIABLE).ok();
    let token = std::env::var("GH_TOKEN").ok();
    let Some(response) =
        credential_response(action, &text, expected_repo.as_deref(), token.as_deref())
    else {
        return 1;
    };
    if io::stdout().write_all(response.as_bytes()).is_ok() && io::stdout().flush().is_ok() {
        0
    } else {
        1
    }
}

/// Pure decision function for `--ralph-git-credential`.
pub(crate) fn credential_response(
    action: &str,
    stdin: &str,
    expected_repo: Option<&str>,
    token: Option<&str>,
) -> Option<String> {
    if action != "get" {
        return None;
    }
    let expected_repo = expected_repo.filter(|slug| RepositoryRef::parse(slug).is_ok())?;
    let token = token.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))?;
    let mut protocol = None;
    let mut host = None;
    let mut path = None;
    for line in stdin.lines() {
        let line = line.trim_end_matches('\r');
        if line.is_empty() {
            break;
        }
        let (key, value) = line.split_once('=')?;
        match key {
            "protocol" => protocol = Some(value),
            "host" => host = Some(value),
            "path" => path = Some(value),
            _ => {}
        }
    }
    if protocol != Some("https") {
        return None;
    }
    if !host.is_some_and(|h| h.eq_ignore_ascii_case("github.com")) {
        return None;
    }
    let raw_path = path?;
    let trimmed = raw_path.trim_start_matches('/').trim_end_matches('/');
    let slug = trimmed
        .strip_suffix(".git")
        .or_else(|| trimmed.strip_suffix(".GIT"))
        .unwrap_or(trimmed);
    if !slug.eq_ignore_ascii_case(expected_repo) {
        return None;
    }
    Some(format!("username=x-access-token\npassword={token}\n\n"))
}

/// Paths created inside a bound run's private folder for Git isolation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IsolatedPaths {
    pub repo: PathBuf,
    pub empty_global_config: PathBuf,
    pub empty_hooks: PathBuf,
    pub empty_template: PathBuf,
    pub unpublished_marker: PathBuf,
}

impl IsolatedPaths {
    pub fn in_run_folder(folder: &Path) -> Self {
        Self {
            repo: folder.join("repo"),
            empty_global_config: folder.join("git-global.empty"),
            empty_hooks: folder.join("git-hooks.empty"),
            empty_template: folder.join("git-template.empty"),
            unpublished_marker: folder.join(UNPUBLISHED_MARKER_FILE),
        }
    }

    pub fn create(&self) -> Result<(), BindingError> {
        create_private_dir(&self.repo)?;
        create_private_dir(&self.empty_hooks)?;
        create_private_dir(&self.empty_template)?;
        super::store::write_private(&self.empty_global_config, b"")
            .map_err(|_| BindingError::WorkspaceFailed)?;
        Ok(())
    }
}

fn create_private_dir(path: &Path) -> Result<(), BindingError> {
    if path.is_dir() {
        return Ok(());
    }
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt as _;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    builder
        .create(path)
        .map_err(|_| BindingError::WorkspaceFailed)
}

/// Builds the ordered list of `git` argument vectors required to initialize an isolated
/// Buddy-owned repository at `paths.repo` pointing strictly at `remote_url`.
pub fn isolated_init_commands(
    paths: &IsolatedPaths,
    bound: &BoundPlan,
    remote_url: &str,
    credential_helper: Option<&str>,
) -> Vec<Vec<OsString>> {
    let mut commands: Vec<Vec<OsString>> = Vec::new();
    let repo_str = paths.repo.as_os_str().to_owned();
    let hooks_str = paths.empty_hooks.as_os_str().to_owned();
    let mut template_arg = OsString::from("--template=");
    template_arg.push(paths.empty_template.as_os_str());
    commands.push(vec![
        "init".into(),
        "-q".into(),
        template_arg,
        "-b".into(),
        bound.default_branch.clone().into(),
        repo_str.clone(),
    ]);
    let config = |args: &[&str]| -> Vec<OsString> {
        let mut cmd = vec!["-C".into(), repo_str.clone(), "config".into()];
        cmd.extend(args.iter().map(OsString::from));
        cmd
    };
    commands.push(vec![
        "-C".into(),
        repo_str.clone(),
        "config".into(),
        "core.hooksPath".into(),
        hooks_str,
    ]);
    commands.push(config(&["http.followRedirects", "false"]));
    commands.push(config(&["protocol.ssh.allow", "never"]));
    commands.push(config(&["submodule.recurse", "false"]));
    if remote_url.starts_with("https://") {
        commands.push(config(&["protocol.file.allow", "never"]));
        commands.push(config(&["credential.helper", ""]));
        commands.push(config(&["credential.useHttpPath", "true"]));
        if let Some(helper) = credential_helper {
            commands.push(config(&[
                "--add",
                "credential.https://github.com.helper",
                helper,
            ]));
        }
    }
    commands.push(vec![
        "-C".into(),
        repo_str.clone(),
        "remote".into(),
        "add".into(),
        "origin".into(),
        remote_url.into(),
    ]);
    commands.push(vec![
        "-C".into(),
        repo_str.clone(),
        "fetch".into(),
        "-q".into(),
        "--no-tags".into(),
        "origin".into(),
        format!(
            "+refs/heads/{0}:refs/remotes/origin/{0}",
            bound.default_branch
        )
        .into(),
    ]);
    if bound.detach_head {
        commands.push(vec![
            "-C".into(),
            repo_str,
            "checkout".into(),
            "-q".into(),
            "--detach".into(),
            format!("origin/{}", bound.default_branch).into(),
        ]);
    } else {
        commands.push(vec![
            "-C".into(),
            repo_str.clone(),
            "checkout".into(),
            "-q".into(),
            "-B".into(),
            bound.default_branch.clone().into(),
            format!("origin/{}", bound.default_branch).into(),
        ]);
        commands.push(vec![
            "-C".into(),
            repo_str,
            "branch".into(),
            "-q".into(),
            "--set-upstream-to".into(),
            format!("origin/{}", bound.default_branch).into(),
        ]);
    }
    commands
}

/// Initializes an isolated repository directly (used by tests to exercise real Git
/// isolation end-to-end against disposable bare repositories).
#[cfg(test)]
pub(crate) fn prepare_isolated_repository_for_test(
    folder: &Path,
    tools: &Tools,
    bound: &BoundPlan,
    remote_url: &str,
    token: &str,
    account: Option<&str>,
    credential_helper: Option<&str>,
) -> Result<IsolatedPaths, BindingError> {
    let paths = IsolatedPaths::in_run_folder(folder);
    paths.create()?;
    let env = bound_process_environment(bound, &paths, account, token);
    let deadline = Instant::now() + Duration::from_secs(30);
    for args in isolated_init_commands(&paths, bound, remote_url, credential_helper) {
        let mut command = Command::new(&tools.git);
        command
            .env_clear()
            .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("PATH", &tools.path)
            .current_dir(folder)
            .args(&args);
        run_bounded(command, deadline, MAX_SMALL_OUTPUT)
            .map_err(|_| BindingError::WorkspaceFailed)?;
    }
    Ok(paths)
}

#[cfg(test)]
#[path = "binding_tests.rs"]
mod tests;
