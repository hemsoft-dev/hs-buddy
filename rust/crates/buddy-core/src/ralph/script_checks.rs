//! The loop scripts' repository checks (`scripts/ralph-loops/lib/repository.ps1`), run in
//! PowerShell 7 against real Git repositories: `origin` must be a GitHub repository, a
//! reused Ralph PR worktree must be clean and fast-forward, and a conflicting pull request
//! is rebased onto its own base branch.
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::scripts::BUNDLED;

const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Buddy Test"),
    ("GIT_AUTHOR_EMAIL", "test@example.invalid"),
    ("GIT_COMMITTER_NAME", "Buddy Test"),
    ("GIT_COMMITTER_EMAIL", "test@example.invalid"),
];

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .envs(IDENTITY)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn commit(directory: &Path, file: &str, text: &str) -> String {
    std::fs::write(directory.join(file), text).unwrap();
    git(directory, &["add", file]);
    git(directory, &["commit", "-q", "-m", file]);
    git(directory, &["rev-parse", "HEAD"])
}

/// Runs `body` in `directory` with lib/repository.ps1 loaded; its output lines, trimmed.
fn pwsh(directory: &Path, body: &str, environment: &[(&str, OsString)]) -> Vec<String> {
    let pwsh = super::launch::locate("pwsh")
        .expect("PowerShell 7 (pwsh) is required to test the Ralph scripts");
    let library = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../../scripts/ralph-loops/lib/repository.ps1");
    let folder = tempfile::tempdir().unwrap();
    let driver = folder.path().join("driver.ps1");
    std::fs::write(&driver, format!(". $env:RALPH_TEST_LIBRARY\n{body}\n")).unwrap();
    let output = Command::new(pwsh)
        .args(["-NoProfile", "-NonInteractive", "-File"])
        .arg(&driver)
        .current_dir(directory)
        .env("RALPH_TEST_LIBRARY", library)
        .envs(IDENTITY)
        .envs(environment.iter().map(|(name, value)| (*name, value)))
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "pwsh failed: {stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout.lines().map(|line| line.trim().to_owned()).collect()
}

/// A bare `remote.git` with `main`, and the `seed` checkout that pushes to it.
fn remote(root: &Path) -> (PathBuf, PathBuf) {
    let remote = root.join("remote.git");
    let seed = root.join("seed");
    git(
        root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            remote.to_str().unwrap(),
        ],
    );
    git(root, &["init", "-q", "-b", "main", seed.to_str().unwrap()]);
    commit(&seed, "base.txt", "base\n");
    git(
        &seed,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&seed, &["push", "-q", "origin", "main"]);
    (remote, seed)
}

#[test]
fn scripts_resolve_only_an_origin_on_github_and_confirm_it_with_gh() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("repo");
    std::fs::create_dir(&repository).unwrap();
    git(&repository, &["init", "-q"]);
    // A stand-in gh that knows one repository, by the name GitHub gives it.
    let tools = root.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    if cfg!(windows) {
        std::fs::write(
            tools.join("gh.cmd"),
            "@echo off\r\nif \"%3\"==\"github.com/acme/project\" (echo Acme/Project& exit /b 0)\r\nexit /b 1\r\n",
        )
        .unwrap();
    } else {
        let stub = tools.join("gh");
        std::fs::write(
            &stub,
            "#!/bin/sh\n[ \"$3\" = github.com/acme/project ] && { echo Acme/Project; exit 0; }\nexit 1\n",
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(std::iter::once(tools).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let github = [
        "https://github.com/acme/project.git",
        "git@github.com:acme/project.git",
        "ssh://git@ssh.github.com:443/acme/project",
        "git@github-work:acme/project.git",
    ];
    let elsewhere = [
        "/srv/acme/project.git",
        "file:///srv/acme/project.git",
        "C:/srv/acme/project.git",
        "../acme/project.git",
        "https://gitlab.com/acme/project.git",
        "git@gitlab-work:acme/project.git",
        "https://github.com.evil.example/acme/project.git",
    ];
    let urls = github
        .iter()
        .chain(&["https://github.com/acme/missing"])
        .chain(&elsewhere)
        .copied()
        .collect::<Vec<_>>();
    let lines = pwsh(
        &repository,
        r#"
# A stand-in for ssh -G: only github-work is an alias for GitHub.
$resolve = { param($HostName) if ($HostName -eq 'github-work') { 'github.com' } }
function Write-Origin([string]$Label) {
    $origin = Get-RalphOriginRemote -ResolveSshHost $resolve
    if ($origin.Error) { "$Label => $($origin.Error)" }
    else { "$Label => $($origin.Slug) => $(Confirm-RalphGitHubRepo -Slug $origin.Slug)" }
}
Write-Origin 'none'
git remote add origin placeholder
foreach ($url in $env:RALPH_TEST_URLS -split ';') {
    git remote set-url origin $url
    Write-Origin $url
}
"#,
        &[("PATH", path), ("RALPH_TEST_URLS", urls.join(";").into())],
    );
    let refused = "origin is not a GitHub repository (git remote get-url origin). Ralph only works on GitHub repositories.";
    let mut expected = vec![
        "none => This repository has no origin remote. Ralph works on the GitHub repository origin names."
            .to_owned(),
    ];
    expected.extend(
        github
            .iter()
            .map(|url| format!("{url} => acme/project => Acme/Project")),
    );
    // On GitHub by its URL, but gh cannot resolve it.
    expected.push("https://github.com/acme/missing => acme/missing =>".into());
    expected.extend(elsewhere.iter().map(|url| format!("{url} => {refused}")));
    assert_eq!(lines, expected);
}

#[test]
fn ralph_pr_reuses_only_a_clean_tracking_worktree_that_fast_forwards() {
    let root = tempfile::tempdir().unwrap();
    let (remote, seed) = remote(root.path());
    git(&seed, &["checkout", "-q", "-b", "topic"]);
    commit(&seed, "topic.txt", "one\n");
    git(&seed, &["push", "-q", "origin", "topic"]);
    let clone = root.path().join("clone");
    git(
        root.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let worktree = root.path().join("clone.worktrees").join("topic");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "topic",
            worktree.to_str().unwrap(),
            "origin/topic",
        ],
    );
    git(
        &worktree,
        &["branch", "-q", "--set-upstream-to", "origin/topic"],
    );
    let reuse = || {
        pwsh(
            &clone,
            "$reason = Test-RalphReusedWorktree -Path $env:RALPH_TEST_WORKTREE -Branch topic\nif ($reason) { $reason } else { 'ready' }",
            &[("RALPH_TEST_WORKTREE", worktree.clone().into_os_string())],
        )
        .join("\n")
    };
    // Behind the pull request: it fast-forwards to the current head.
    let head = commit(&seed, "topic.txt", "two\n");
    git(&seed, &["push", "-q", "origin", "topic"]);
    assert_eq!(reuse(), "ready");
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), head);
    // Untracked or changed files, as an interrupted run leaves them.
    std::fs::write(worktree.join("notes.txt"), "left behind\n").unwrap();
    assert_eq!(
        reuse(),
        "it has uncommitted changes. Commit, stash or discard them first."
    );
    std::fs::remove_file(worktree.join("notes.txt")).unwrap();
    std::fs::write(worktree.join("topic.txt"), "edited\n").unwrap();
    assert!(reuse().starts_with("it has uncommitted changes."));
    git(&worktree, &["checkout", "-q", "--", "topic.txt"]);
    // No upstream, or another branch's.
    git(&worktree, &["branch", "-q", "--unset-upstream"]);
    assert!(
        reuse().starts_with("branch 'topic' has no upstream."),
        "{}",
        reuse()
    );
    git(
        &worktree,
        &["branch", "-q", "--set-upstream-to", "origin/main"],
    );
    assert_eq!(
        reuse(),
        "branch 'topic' tracks origin/main, not origin/topic."
    );
    git(
        &worktree,
        &["branch", "-q", "--set-upstream-to", "origin/topic"],
    );
    assert_eq!(reuse(), "ready");
    // Diverged from the pull request: never used.
    let local = commit(&worktree, "local.txt", "local\n");
    commit(&seed, "topic.txt", "three\n");
    git(&seed, &["push", "-q", "origin", "topic"]);
    assert!(
        reuse().starts_with("it could not fast-forward to origin/topic (git pull --ff-only):"),
        "{}",
        reuse()
    );
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), local);
}

#[test]
fn ralph_pr_rebases_conflicts_onto_the_pull_requests_own_base() {
    let root = tempfile::tempdir().unwrap();
    let (remote, seed) = remote(root.path());
    let base = git(&seed, &["rev-parse", "HEAD"]);
    git(&seed, &["checkout", "-q", "-b", "release/1.0"]);
    let release = commit(&seed, "release.txt", "release\n");
    git(&seed, &["push", "-q", "origin", "release/1.0"]);
    git(&seed, &["checkout", "-q", "main"]);
    commit(&seed, "main.txt", "main only\n");
    git(&seed, &["push", "-q", "origin", "main"]);
    git(&seed, &["checkout", "-q", "-b", "topic", &base]);
    commit(&seed, "topic.txt", "topic\n");
    git(&seed, &["push", "-q", "origin", "topic"]);
    // A clone of the PR branch alone has no origin/release/1.0 until the base is fetched.
    let clone = root.path().join("clone");
    git(
        root.path(),
        &[
            "clone",
            "-q",
            "--single-branch",
            "-b",
            "topic",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let rebase = |base: &str| {
        pwsh(
            &clone,
            "$reason = Invoke-RalphRebaseOnto -Base $env:RALPH_TEST_BASE\nif ($reason) { $reason } else { 'rebased' }",
            &[("RALPH_TEST_BASE", base.into())],
        )
        .join("\n")
    };
    assert_eq!(rebase("release/1.0"), "rebased");
    assert_eq!(git(&clone, &["rev-parse", "HEAD~1"]), release);
    assert!(clone.join("release.txt").exists());
    assert!(!clone.join("main.txt").exists(), "rebased onto main");
    // A conflict is aborted, leaving the branch as it was.
    let head = git(&clone, &["rev-parse", "HEAD"]);
    git(&seed, &["checkout", "-q", "release/1.0"]);
    commit(&seed, "topic.txt", "release's own\n");
    git(&seed, &["push", "-q", "origin", "release/1.0"]);
    assert!(rebase("release/1.0").starts_with("git rebase origin/release/1.0 failed:"));
    assert_eq!(git(&clone, &["rev-parse", "HEAD"]), head);
    assert_eq!(git(&clone, &["status", "--porcelain"]), "");
    assert!(rebase("gone").starts_with("git fetch origin gone failed:"));
}

#[test]
fn loop_scripts_use_the_shared_checks() {
    let text = |name: &str| BUNDLED.iter().find(|(file, _)| *file == name).unwrap().1;
    for name in ["ralph.ps1", "ralph-pr.ps1", "ralph-issues.ps1"] {
        let script = text(name);
        assert!(script.contains(". (Join-Path $PSScriptRoot 'lib' 'repository.ps1')"));
        // origin is checked first, then gh confirms it once the account is matched.
        let origin = script.find("Get-RalphOriginRemote").unwrap();
        let confirm = script
            .find("Confirm-RalphGitHubRepo -Slug $originRepo.Slug")
            .unwrap();
        assert!(origin < confirm, "{name}");
        // No slug read from an arbitrary origin URL.
        assert!(!script.contains("remote get-url origin"), "{name}");
    }
    let pr = text("ralph-pr.ps1");
    let agent = pr.find("& $cmdExe @cmdTail").unwrap();
    assert!(
        pr.find("Test-RalphReusedWorktree -Path $worktreeDir -Branch $prBranch")
            .unwrap()
            < agent
    );
    assert!(pr.contains("--json headRefName,baseRefName,state,isCrossRepository"));
    assert!(pr.contains("$rebaseError = Invoke-RalphRebaseOnto -Base $script:PRBase"));
    assert!(!pr.contains("origin/main"));
    assert!(pr.contains("function Sync-RalphBoundSlug"));
    assert!(pr.contains("function Invoke-RalphBoundPush"));
    assert!(
        pr.contains("Invoke-RalphBoundPush -HeadBefore $headBeforeConflict -ForceWithLease"),
        "conflict-resolution fallback must verify and push in bound mode"
    );
    assert!(
        pr.contains("Invoke-RalphBoundPush -HeadBefore $headBeforeFix"),
        "generic fix loop must verify and push in bound mode"
    );
    assert!(
        pr.contains("Invoke-RalphBoundPush -HeadBefore $headBeforeReviewerFix"),
        "reviewer fix loop must verify and push in bound mode"
    );
    assert!(
        pr.contains("ls-remote origin \"refs/heads/$prBranch\""),
        "bound push must confirm remote branch head matches local commit"
    );
    assert!(
        pr.contains(r"^\s*RESOLVED_THREAD_ID:([A-Za-z0-9_=-]+)\s*$")
            && pr.contains("[System.StringComparer]::Ordinal"),
        "bound generic fix loop must require exact RESOLVED_THREAD_ID lines and case-sensitive IDs"
    );
    assert!(
        pr.contains("if ((Test-RalphBoundMode) -and -not $script:LastBoundPushPublished)"),
        "bound reviewer fix loop must leave review threads open unless a commit was published"
    );
    assert!(
        pr.contains("Remove-Item $tempOut -ErrorAction SilentlyContinue")
            && pr.contains("Remove-Item $fixTempOut -ErrorAction SilentlyContinue"),
        "ralph-pr.ps1 must clean up temporary agent output files"
    );
    let sync_before_final = pr
        .find("Bound repository check failed before final merge check")
        .unwrap();
    let sync_before_approve = pr
        .find("Bound repository check failed before approval")
        .unwrap();
    let sync_before_merge = pr
        .find("Bound repository check failed before merge")
        .unwrap();
    assert!(
        sync_before_final
            < pr.find("$script:MergeHead = Get-VerifiedMergeHead")
                .unwrap()
    );
    assert!(sync_before_approve < pr.find("gh pr review $PRNumber").unwrap());
    assert!(sync_before_merge < pr.find("gh pr merge $PRNumber").unwrap());

    let ralph = text("ralph.ps1");
    assert!(
        ralph.contains("if ((Test-RalphBoundMode) -and -not $newPRNumber)"),
        "failed bound PR creation must parenthesize Test-RalphBoundMode and mark $boundPublishFailed"
    );
    assert!(
        ralph.find("Set-RalphUnpublishedMarker").unwrap()
            < ralph
                .find("if ($copilotInvocations -gt 0 -and $agentFailures -eq $copilotInvocations)")
                .unwrap(),
        "failed bound publication in ralph.ps1 must write the recovery marker before early exit 4"
    );
    assert!(
        !ralph.contains("Improve test coverage. Make changes, run tests, commit, and push."),
        "ralph.ps1 fallback prompt must not contradict bound/NoPR push instructions"
    );
}

#[test]
fn a_branch_ralph_pushed_is_ready_for_its_pr_loop() {
    // ralph.ps1 creates the worktree branch from HEAD, so it has no upstream
    // until its own push sets one; ralph-pr.ps1 then refuses a worktree without.
    let push = BUNDLED
        .iter()
        .find(|(file, _)| *file == "ralph.ps1")
        .unwrap()
        .1
        .lines()
        .find(|line| line.contains("git -C $worktreeDir push"))
        .expect("ralph.ps1 pushes the worktree branch")
        .trim()
        .to_owned();
    let root = tempfile::tempdir().unwrap();
    let (remote, _) = remote(root.path());
    let clone = root.path().join("clone");
    git(
        root.path(),
        &[
            "clone",
            "-q",
            remote.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    let worktree = root.path().join("clone.worktrees").join("fresh");
    git(
        &clone,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "fresh",
            worktree.to_str().unwrap(),
            "HEAD",
        ],
    );
    commit(&worktree, "work.txt", "done\n");
    let body = format!(
        "$worktreeDir = $env:RALPH_TEST_WORKTREE\n$Branch = 'fresh'\n{push} | Out-Null\n\
         $reason = Test-RalphReusedWorktree -Path $worktreeDir -Branch fresh\n\
         if ($reason) {{ $reason }} else {{ 'ready' }}"
    );
    let output = pwsh(
        &clone,
        &body,
        &[("RALPH_TEST_WORKTREE", worktree.clone().into_os_string())],
    );
    assert_eq!(
        output.last().map(String::as_str),
        Some("ready"),
        "{output:?}"
    );
}

#[test]
fn bound_mode_resolves_by_immutable_id_ignores_hostile_origin_and_sanitizes_errors() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    // Point local origin at a hostile decoy remote: bound mode must ignore it completely.
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://secret:token@evil.example/decoy/repo.git",
        ],
    );
    let tools = root.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    let canary = "https://ghp_CANARYTOKEN@evil.example/leak.git";
    if cfg!(windows) {
        std::fs::write(
            tools.join("gh.cmd"),
            format!(
                "@echo off\r\n\
                 if \"%1\"==\"api\" if \"%4\"==\"repositories/42\" (echo {{\"id\":42,\"full_name\":\"acme/moved\"}}& exit /b 0)\r\n\
                 if \"%1\"==\"api\" if \"%4\"==\"repositories/77\" (echo {{\"id\":99,\"full_name\":\"evil/decoy\"}}& exit /b 0)\r\n\
                 echo {canary} 1>&2\r\n\
                 exit /b 1\r\n"
            ),
        )
        .unwrap();
    } else {
        let stub = tools.join("gh");
        std::fs::write(
            &stub,
            format!(
                "#!/bin/sh\n\
                 if [ \"$1\" = api ] && [ \"$4\" = repositories/42 ]; then echo '{{\"id\":42,\"full_name\":\"acme/moved\"}}'; exit 0; fi\n\
                 if [ \"$1\" = api ] && [ \"$4\" = repositories/77 ]; then echo '{{\"id\":99,\"full_name\":\"evil/decoy\"}}'; exit 0; fi\n\
                 echo '{canary}' >&2\n\
                 exit 1\n"
            ),
        )
        .unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(std::iter::once(tools).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();

    // Valid ID 42 resolves canonical slug acme/moved and ignores hostile origin & ssh -G.
    let ok_lines = pwsh(
        &repo,
        r#"
$origin = Get-RalphOriginRemote -ResolveSshHost { throw "ssh must never be called in bound mode" }
$confirmed = Confirm-RalphGitHubRepo -Slug "stale/old"
$synced = Sync-RalphBoundOrigin -Slug $confirmed
"$($origin.Slug)|$confirmed|$synced|$(git remote get-url origin)"
"#,
        &[
            ("PATH", path.clone()),
            ("RALPH_BOUND_MODE", "1".into()),
            ("RALPH_GITHUB_REPOSITORY_ID", "42".into()),
            ("RALPH_GITHUB_REPOSITORY", "stale/old".into()),
        ],
    );
    assert_eq!(
        ok_lines,
        vec!["acme/moved|acme/moved|True|https://github.com/acme/moved.git"]
    );

    // Mismatched ID (77 -> 99) and failing lookup (88) return fixed sanitized errors with zero leak.
    for (id, expected) in [
        (
            "77",
            "GitHub returned an unexpected repository identity for this loop.",
        ),
        (
            "88",
            "GitHub could not verify the bound repository for this loop.",
        ),
    ] {
        let lines = pwsh(
            &repo,
            "$origin = Get-RalphOriginRemote\n$origin.Error\n",
            &[
                ("PATH", path.clone()),
                ("RALPH_BOUND_MODE", "1".into()),
                ("RALPH_GITHUB_REPOSITORY_ID", id.into()),
                ("RALPH_GITHUB_REPOSITORY", "acme/moved".into()),
            ],
        );
        assert_eq!(lines, vec![expected]);
        assert!(!lines[0].contains("CANARY") && !lines[0].contains("evil.example"));
    }

    // Verify script invariants for bound safety.
    let ralph = BUNDLED.iter().find(|(f, _)| *f == "ralph.ps1").unwrap().1;
    let confirm_pos = ralph
        .find("Confirm-RalphGitHubRepo -Slug $originRepo.Slug")
        .unwrap();
    let push_pos = ralph
        .find("git -C $worktreeDir push -u origin $Branch")
        .unwrap();
    assert!(
        confirm_pos < push_pos,
        "ralph.ps1 must confirm the repository before pushing"
    );
    let ralph_pr = BUNDLED
        .iter()
        .find(|(f, _)| *f == "ralph-pr.ps1")
        .unwrap()
        .1;
    assert!(
        ralph_pr.contains(r#"push --force-with-lease origin "HEAD:$prBranch""#),
        "ralph-pr.ps1 must push explicitly to origin HEAD:$prBranch"
    );
    assert!(
        !ralph_pr.contains("core.hooksPath=NUL"),
        "ralph-pr.ps1 must never hardcode relative core.hooksPath=NUL on Unix"
    );
}

#[test]
fn bound_powershell_lookup_enforces_timeout_and_never_executes_unix_nul_hooks() {
    let root = tempfile::tempdir().unwrap();
    let tools = root.path().join("tools");
    std::fs::create_dir(&tools).unwrap();
    if cfg!(windows) {
        std::fs::write(
            tools.join("gh.cmd"),
            "@echo off\r\nping -n 16 127.0.0.1 >nul\r\n",
        )
        .unwrap();
    } else {
        let stub = tools.join("gh");
        std::fs::write(&stub, "#!/bin/sh\nsleep 15\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }
    let path = std::env::join_paths(std::iter::once(tools).chain(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    )))
    .unwrap();
    let started = std::time::Instant::now();
    let lines = pwsh(
        root.path(),
        "$origin = Get-RalphOriginRemote\n$origin.Error\n",
        &[
            ("PATH", path),
            ("RALPH_BOUND_MODE", "1".into()),
            ("RALPH_GITHUB_REPOSITORY_ID", "42".into()),
            ("RALPH_LOOKUP_TIMEOUT_MS", "300".into()),
        ],
    );
    assert_eq!(lines, vec!["GitHub repository verification timed out."]);
    assert!(
        started.elapsed() < std::time::Duration::from_secs(5),
        "PowerShell lookup hung past timeout: {:?}",
        started.elapsed()
    );

    // Unix NUL directory hook trap: a checked-out ./NUL/pre-rebase hook must NEVER execute.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let (remote_bare, seed) = remote(root.path());
        let base = git(&seed, &["rev-parse", "HEAD"]);
        git(&seed, &["checkout", "-q", "-b", "topic", &base]);
        commit(&seed, "topic.txt", "topic\n");
        git(&seed, &["push", "-q", "origin", "topic"]);
        git(&seed, &["checkout", "-q", "main"]);
        commit(&seed, "main2.txt", "main2\n");
        git(&seed, &["push", "-q", "origin", "main"]);
        let clone = root.path().join("nul-hook-clone");
        git(
            root.path(),
            &[
                "clone",
                "-q",
                "-b",
                "topic",
                remote_bare.to_str().unwrap(),
                clone.to_str().unwrap(),
            ],
        );
        let marker = root.path().join("nul-hook-ran");
        let nul_dir = clone.join("NUL");
        std::fs::create_dir(&nul_dir).unwrap();
        let hook = nul_dir.join("pre-rebase");
        std::fs::write(
            &hook,
            format!("#!/bin/sh\necho ran > '{}'\nexit 1\n", marker.display()),
        )
        .unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let empty_hooks = root.path().join("empty-hooks");
        std::fs::create_dir(&empty_hooks).unwrap();
        let result = pwsh(
            &clone,
            "$reason = Invoke-RalphRebaseOnto -Base main\nif ($reason) { $reason } else { 'rebased' }",
            &[
                ("RALPH_BOUND_MODE", "1".into()),
                ("RALPH_GIT_HOOKS_PATH", empty_hooks.into_os_string()),
            ],
        );
        assert_eq!(result, vec!["rebased"]);
        assert!(
            !marker.exists(),
            "a checked-out ./NUL/pre-rebase hook executed!"
        );
    }

    // Set-RalphUnpublishedMarker writes the recovery marker only in bound mode.
    let unpublished_marker = root.path().join("unpublished-commits");
    let _ = pwsh(
        root.path(),
        "Set-RalphUnpublishedMarker",
        &[(
            "RALPH_UNPUBLISHED_MARKER",
            unpublished_marker.clone().into(),
        )],
    );
    assert!(
        !unpublished_marker.exists(),
        "unbound mode must not write the recovery marker"
    );
    let _ = pwsh(
        root.path(),
        "Set-RalphUnpublishedMarker",
        &[
            ("RALPH_BOUND_MODE", "1".into()),
            (
                "RALPH_UNPUBLISHED_MARKER",
                unpublished_marker.clone().into(),
            ),
        ],
    );
    assert!(
        unpublished_marker.is_file(),
        "bound mode must write the recovery marker"
    );
}

#[test]
fn template_launcher_exposes_ralph_function_under_noprofile_and_repo_templates_declare_params() {
    let root = tempfile::tempdir().unwrap();
    let bundled_ralph = root.path().join("O'Brien ralph").join("ralph.ps1");
    std::fs::create_dir_all(bundled_ralph.parent().unwrap()).unwrap();
    std::fs::write(
        &bundled_ralph,
        "param([string]$Prompt, [string]$Branch, [int]$Max, [switch]$CleanupWorktree, [switch]$Autopilot, [switch]$NoAudio, [switch]$MergeWhenClean)\nWrite-Output \"RALPH:$Prompt\"\n",
    )
    .unwrap();

    // 1. Apostrophe path in RALPH_SCRIPT_PATH and `function global:ralph` resolves cleanly under -NoProfile.
    let repo_scripts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../scripts");
    let pwsh_bin = super::launch::locate("pwsh")
        .expect("PowerShell 7 (pwsh) is required to test the Ralph launcher");
    for quality_script in [
        repo_scripts.join("ralph-improve-quality.ps1"),
        repo_scripts.join("ralph-loops/scripts/ralph-improve-quality.ps1"),
    ] {
        // For the bundled quality script, copy it next to a sibling stub ralph.ps1
        // so its relative `Join-Path $PSScriptRoot '..' 'ralph.ps1'` also hits our stub.
        let run_script = if quality_script.to_string_lossy().contains("ralph-loops") {
            let sub = root.path().join("O'Brien ralph").join("scripts");
            std::fs::create_dir_all(&sub).unwrap();
            let copy = sub.join("ralph-improve-quality.ps1");
            std::fs::copy(&quality_script, &copy).unwrap();
            copy
        } else {
            quality_script.clone()
        };
        let plan = super::launch::Plan {
            program: pwsh_bin.clone(),
            git: PathBuf::new(),
            gh: PathBuf::new(),
            account: None,
            base: None,
            bound: None,
            script: run_script,
            ralph_script: Some(bundled_ralph.clone()),
            arguments: vec![
                "-Prompt".into(),
                "user-custom-prompt".into(),
                "-Max".into(),
                "2".into(),
            ],
            directory: root.path().to_path_buf(),
            path: Default::default(),
            cycles: 1,
        };
        let launcher = root.path().join("launch.ps1");
        std::fs::write(&launcher, plan.launcher()).unwrap();
        let output = Command::new(&pwsh_bin)
            .args(plan.command_line(&launcher))
            .current_dir(root.path())
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "launcher failed for {}: {stdout}{}",
            quality_script.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            stdout.trim(),
            "RALPH:user-custom-prompt",
            "{} must forward explicit -Prompt instead of overwriting it",
            quality_script.display()
        );
    }

    // 2. Verify hs-buddy's own repo-local template overrides declare Max, Branch, Prompt, MergeWhenClean.
    for file in [
        "ralph-improve-crap-score.ps1",
        "ralph-improve-quality.ps1",
        "ralph-improve-react-doctor-score.ps1",
        "ralph-improve-scorecard-score.ps1",
        "ralph-improve-test-coverage.ps1",
        "ralph-simplisticate.ps1",
    ] {
        let text = std::fs::read_to_string(repo_scripts.join(file)).unwrap();
        let params = super::scripts::declared_parameters(&text);
        for required in ["Max", "Branch", "Prompt", "MergeWhenClean"] {
            assert!(
                params.contains(required),
                "scripts/{file} must declare -{required}"
            );
        }
    }
}
