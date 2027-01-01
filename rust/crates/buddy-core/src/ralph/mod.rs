//! Ralph loops: validated launches of the bundled agent-loop scripts, each owned by a
//! detached host process so a loop survives the app closing and is never started twice.
//! See `docs/NATIVE-RALPH.md`.
pub mod binding;
pub mod host;
pub mod launch;
#[cfg(unix)]
mod marked;
pub mod progress;
#[cfg(test)]
mod script_checks;
pub mod scripts;
pub mod store;

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub use binding::run_ralph_git_credential;
pub use host::{run_ralph_exec, run_ralph_host};
use launch::{Launch, Plan};
use scripts::Scripts;
use store::Store;

/// A validated, tool-checked launch ready to record under the [`Store`] lock.
///
/// Produced by [`prepare`] without holding the store lock so network-dependent GitHub
/// identity resolution never blocks store reads or stop requests.
#[derive(Clone, Debug)]
pub struct PreparedLaunch {
    pub launch: Launch,
    pub tools: launch::Tools,
    pub script: PathBuf,
    pub ralph_script: Option<PathBuf>,
    pub declared: BTreeSet<String>,
    pub repository_key: Option<PathBuf>,
    pub base: Option<launch::CycleBase>,
    pub bound: Option<binding::BoundPlan>,
    pub cycles: u32,
}

/// Validates `launch`, checks external tools, and resolves GitHub repository identity
/// (when bound) within a bounded deadline. Runs without holding the [`Store`] lock.
pub fn prepare(root: &Path, launch: Launch) -> Result<PreparedLaunch, String> {
    prepare_with(
        root,
        launch,
        launch::discover_installed,
        binding::LOOKUP_DEADLINE,
    )
}

pub(crate) fn prepare_with(
    root: &Path,
    launch: Launch,
    discover: impl FnOnce() -> Result<launch::Tools, String>,
    lookup_budget: std::time::Duration,
) -> Result<PreparedLaunch, String> {
    let scripts = if launch.github_binding.is_some() {
        Scripts::prepare_bundled(root)?
    } else {
        Scripts::prepare(root)?
    };
    let catalog = scripts.catalog()?;
    let (script, declared) = launch.validate(&catalog, &scripts)?;
    // Drop an unedited bundled default prompt when a repo-local override is selected
    // so the override's own customized prompt is not replaced.
    let mut launch = launch;
    launch.prompt = launch.effective_prompt(&scripts, &script);
    let ralph_script =
        matches!(launch.script, launch::Script::Template(_)).then(|| scripts.path("ralph.ps1"));
    // Recorded with Default spelled out for parameters the script accepts, so
    // Retry repeats the same choices without failing on minimal overrides.
    let mut launch = launch.resolved_for(&catalog, &declared);
    let tools = discover()?;
    let (repository_key, base, bound) = if let Some(binding) = launch.github_binding.clone() {
        let deadline = Instant::now() + lookup_budget;
        binding::verify_git_version_for_binding(&tools, deadline).map_err(String::from)?;
        let repository_key = (!launch.repository.as_os_str().is_empty())
            .then(|| binding::verify_repository_bounded(&launch.repository, &tools))
            .flatten();
        let resolved = binding::resolve_bound_repository(
            &tools,
            &binding,
            launch.account.as_deref(),
            deadline,
        )
        .map_err(String::from)?;
        // Refresh display metadata while keeping the immutable repository ID unchanged.
        launch.github_binding = Some(binding::GitHubBinding {
            repository_id: resolved.repository_id,
            display_slug: resolved.canonical_slug.clone(),
        });
        let commit_identity = binding::read_commit_identity(
            &tools,
            (!launch.repository.as_os_str().is_empty()).then_some(launch.repository.as_path()),
            launch.account.as_deref(),
        );
        let bound = binding::BoundPlan {
            repository_id: resolved.repository_id,
            canonical_slug: resolved.canonical_slug,
            default_branch: resolved.default_branch,
            commit_identity,
            detach_head: launch.script == launch::Script::Pr,
        };
        (repository_key, None, Some(bound))
    } else {
        let repository_key = launch::verify_repository(&launch.repository, &tools)?;
        launch::verify_github_origin(
            &launch.repository,
            &tools,
            crate::crew::project::resolve_ssh_host,
        )?;
        let base = if launch.script.uses_cycles() && launch.cycles > 1 {
            // Origin is asked as the account the run will work as.
            let token = match &launch.account {
                Some(account) => Some(launch::account_token(&tools, account)?),
                None => None,
            };
            Some(launch::verify_cycle_base(
                &launch.repository,
                &tools,
                token.as_deref(),
            )?)
        } else {
            None
        };
        (Some(repository_key), base, None)
    };
    let cycles = if launch.script.uses_cycles() {
        launch.cycles
    } else {
        1
    };
    Ok(PreparedLaunch {
        launch,
        tools,
        script,
        ralph_script,
        declared,
        repository_key,
        base,
        bound,
        cycles,
    })
}

/// Records `prepared` in `store`, spawns its detached host, and prunes old runs.
/// Holds the [`Store`] lock only for local disk writes and spawning.
pub fn start_prepared(
    store: &mut Store,
    executable: &Path,
    prepared: PreparedLaunch,
    retry_of: Option<String>,
) -> Result<String, String> {
    let PreparedLaunch {
        launch,
        tools,
        script,
        ralph_script,
        declared,
        repository_key,
        base,
        bound,
        cycles,
    } = prepared;
    let prompt = !launch.prompt.trim().is_empty();
    let id = store.create(launch.clone(), retry_of, repository_key, |folder| Plan {
        program: tools.pwsh.clone(),
        git: tools.git.clone(),
        gh: tools.gh.clone(),
        account: launch.account.clone(),
        base: base.clone(),
        bound: bound.clone(),
        script,
        ralph_script,
        arguments: launch.arguments(
            &declared,
            prompt.then(|| folder.join(store::PROMPT)).as_deref(),
        ),
        directory: launch.repository.clone(),
        path: tools.path.clone(),
        cycles,
    })?;
    if let Err(error) = host::spawn_host(executable, &store.folder(&id)) {
        store.discard_unstarted(&id);
        return Err(error);
    }
    // Keep the newest runs; each launch is the point where the list grows.
    store.prune();
    Ok(id)
}

/// Validates `launch`, checks the external tools, records the run and starts its host.
/// Returns the new run's id.
pub fn start(
    store: &mut Store,
    executable: &Path,
    launch: Launch,
    retry_of: Option<String>,
) -> Result<String, String> {
    let prepared = prepare(store.root(), launch)?;
    start_prepared(store, executable, prepared, retry_of)
}

/// Starts a finished, failed, stopped or interrupted run again as a new run.
pub fn retry(store: &mut Store, executable: &Path, id: &str) -> Result<String, String> {
    let run = store.run(id).ok_or("This run no longer exists.")?;
    if run.state.is_active() {
        return Err("This run is still active. Stop it before retrying.".into());
    }
    start(store, executable, run.request.launch, Some(id.to_owned()))
}
