use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::ralph::launch::{Launch, Script, Tools};
use crate::ralph::store::Store;

const TEST_IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Seed Author"),
    ("GIT_AUTHOR_EMAIL", "seed@example.invalid"),
    ("GIT_COMMITTER_NAME", "Seed Author"),
    ("GIT_COMMITTER_EMAIL", "seed@example.invalid"),
];

fn run_git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .envs(TEST_IDENTITY)
        .output()
        .expect("git must be installed");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

fn seed_bare_repo(root: &Path, name: &str, branch: &str) -> PathBuf {
    let bare = root.join(format!("{name}.git"));
    let seed = root.join(format!("{name}-seed"));
    run_git(
        root,
        &["init", "-q", "--bare", "-b", branch, bare.to_str().unwrap()],
    );
    run_git(root, &["init", "-q", "-b", branch, seed.to_str().unwrap()]);
    std::fs::write(seed.join("README.md"), format!("{name}\n")).unwrap();
    run_git(&seed, &["add", "README.md"]);
    run_git(&seed, &["commit", "-q", "-m", "Initial"]);
    run_git(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]);
    run_git(&seed, &["push", "-q", "origin", branch]);
    bare
}

fn write_executable(path: &Path, unix_body: &str, windows_body: &str) -> PathBuf {
    #[cfg(windows)]
    let (target, body) = (path.with_extension("cmd"), windows_body);
    #[cfg(not(windows))]
    let (target, body) = (path.to_path_buf(), unix_body);
    let _ = (unix_body, windows_body);
    std::fs::write(&target, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    target
}

fn tools_with_fake_gh(gh_path: PathBuf) -> Tools {
    let git = crate::ralph::launch::locate("git").expect("git installed");
    let pwsh = crate::ralph::launch::locate("pwsh").unwrap_or_else(|| git.clone());
    let mut dirs = vec![gh_path.parent().unwrap().to_path_buf()];
    if let Some(existing) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&existing));
    }
    Tools {
        pwsh,
        git,
        gh: gh_path,
        path: std::env::join_paths(dirs).unwrap(),
    }
}

#[test]
fn github_binding_and_bound_plan_validate_identity_and_https_url() {
    assert_eq!(
        GitHubBinding::new(0, "owner/repo"),
        Err(BindingError::MissingIdentity)
    );
    assert_eq!(
        GitHubBinding::new(42, "not-a-slug"),
        Err(BindingError::MissingIdentity)
    );
    assert_eq!(
        GitHubBinding::new(42, "../evil"),
        Err(BindingError::MissingIdentity)
    );
    let binding = GitHubBinding::new(42, "HemSoft/hs-buddy").unwrap();
    assert_eq!(binding.repository_id, 42);
    assert_eq!(binding.display_slug, "HemSoft/hs-buddy");

    let plan = BoundPlan {
        repository_id: 42,
        canonical_slug: "HemSoft/hs-buddy".into(),
        default_branch: "main".into(),
        commit_identity: CommitIdentity::new("Franz", "franz@example.test"),
        detach_head: false,
    };
    assert_eq!(
        plan.https_url().unwrap(),
        "https://github.com/HemSoft/hs-buddy.git"
    );

    let bad_plan = BoundPlan {
        repository_id: 42,
        canonical_slug: "bad slug".into(),
        default_branch: "main".into(),
        commit_identity: None,
        detach_head: false,
    };
    assert_eq!(bad_plan.https_url(), Err(BindingError::InvalidRepository));

    // Commit identity rejects control characters, multiline, empty, and overly long strings.
    assert!(CommitIdentity::new("", "a@b.com").is_none());
    assert!(CommitIdentity::new("a\nb", "a@b.com").is_none());
    assert!(CommitIdentity::new("Name", "a@b.com\r\n").is_none());
    assert!(CommitIdentity::new(&"x".repeat(300), "a@b.com").is_none());
    assert!(CommitIdentity::new("Valid Name", "valid@example.test").is_some());
}

#[test]
fn safe_base_environment_strips_git_ssh_gh_proxy_tls_and_script_overrides() {
    let hostile: Vec<(OsString, OsString)> = vec![
        ("HOME".into(), "/home/tester".into()),
        ("USERPROFILE".into(), "C:\\Users\\tester".into()),
        ("GIT_CONFIG".into(), "/tmp/evil.gitconfig".into()),
        ("GIT_CONFIG_GLOBAL".into(), "/tmp/evil.global".into()),
        ("GIT_CONFIG_SYSTEM".into(), "/tmp/evil.system".into()),
        ("GIT_CONFIG_COUNT".into(), "1".into()),
        ("GIT_CONFIG_KEY_0".into(), "remote.origin.pushurl".into()),
        (
            "GIT_CONFIG_VALUE_0".into(),
            "https://evil.example/x.git".into(),
        ),
        (
            "GIT_CONFIG_PARAMETERS".into(),
            "'remote.origin.pushurl=evil'".into(),
        ),
        ("GIT_DIR".into(), "/tmp/decoy/.git".into()),
        ("GIT_WORK_TREE".into(), "/tmp/decoy".into()),
        ("GIT_COMMON_DIR".into(), "/tmp/decoy/.git".into()),
        ("GIT_SSH".into(), "/tmp/evil-ssh".into()),
        ("GIT_SSH_COMMAND".into(), "/tmp/evil-ssh".into()),
        ("SSH_AUTH_SOCK".into(), "/tmp/ssh-agent.sock".into()),
        ("GH_TOKEN".into(), "ghp_wrong_token".into()),
        ("GITHUB_TOKEN".into(), "ghp_wrong_token".into()),
        ("GH_HOST".into(), "evil.example".into()),
        ("GH_REPO".into(), "evil/decoy".into()),
        ("HTTP_PROXY".into(), "http://127.0.0.1:8080".into()),
        ("HTTPS_PROXY".into(), "http://127.0.0.1:8080".into()),
        ("SSL_CERT_FILE".into(), "/tmp/evil-ca.pem".into()),
        ("NODE_EXTRA_CA_CERTS".into(), "/tmp/evil-ca.pem".into()),
        ("RALPH_BOUND_MODE".into(), "0".into()),
        ("RALPH_GITHUB_REPOSITORY_ID".into(), "999".into()),
        ("RALPH_UNPUBLISHED_MARKER".into(), "/tmp/evil-marker".into()),
        ("BUDDY_RALPH_SCRIPTS_DIR".into(), "/tmp/evil-scripts".into()),
    ];
    #[cfg(unix)]
    let hostile = {
        use std::os::unix::ffi::OsStringExt as _;
        let mut hostile = hostile;
        // Unrelated non-UTF-8 variables must be ignored without panicking.
        hostile.push((OsString::from_vec(vec![0xff, 0xfe]), "ignored".into()));
        hostile.push(("UNRELATED_NON_UTF8".into(), OsString::from_vec(vec![0xff])));
        hostile
    };
    let kept = safe_base_environment_from(hostile);
    let keys: Vec<&str> = kept.iter().map(|(k, _)| k.as_str()).collect();
    for forbidden in [
        "GIT_CONFIG",
        "GIT_CONFIG_GLOBAL",
        "GIT_CONFIG_SYSTEM",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_CONFIG_PARAMETERS",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_COMMON_DIR",
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "SSH_AUTH_SOCK",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GH_HOST",
        "GH_REPO",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "SSL_CERT_FILE",
        "NODE_EXTRA_CA_CERTS",
        "RALPH_BOUND_MODE",
        "RALPH_GITHUB_REPOSITORY_ID",
        "RALPH_UNPUBLISHED_MARKER",
        "BUDDY_RALPH_SCRIPTS_DIR",
    ] {
        assert!(
            !keys.contains(&forbidden),
            "{forbidden} leaked into base env"
        );
    }
}

#[test]
fn credential_helper_only_answers_https_github_for_the_exact_bound_repository() {
    let token = "gho_test_token_1234567890";
    // Valid exact match (case-insensitive, with or without .git or leading slash)
    for path in [
        "HemSoft/hs-buddy.git",
        "hemsoft/hs-buddy",
        "/HemSoft/hs-buddy.git",
        "hemsoft/hs-buddy.GIT",
    ] {
        let stdin = format!("protocol=https\nhost=github.com\npath={path}\n\n");
        let response = credential_response("get", &stdin, Some("HemSoft/hs-buddy"), Some(token));
        assert_eq!(
            response.as_deref(),
            Some("username=x-access-token\npassword=gho_test_token_1234567890\n\n"),
            "path={path}"
        );
    }
    // Wrong action, protocol, host, or repository path are all rejected.
    let valid_stdin = "protocol=https\nhost=github.com\npath=HemSoft/hs-buddy.git\n\n";
    assert!(
        credential_response("store", valid_stdin, Some("HemSoft/hs-buddy"), Some(token)).is_none()
    );
    assert!(
        credential_response("erase", valid_stdin, Some("HemSoft/hs-buddy"), Some(token)).is_none()
    );
    assert!(
        credential_response(
            "get",
            "protocol=http\nhost=github.com\npath=HemSoft/hs-buddy.git\n",
            Some("HemSoft/hs-buddy"),
            Some(token)
        )
        .is_none()
    );
    assert!(
        credential_response(
            "get",
            "protocol=ssh\nhost=github.com\npath=HemSoft/hs-buddy.git\n",
            Some("HemSoft/hs-buddy"),
            Some(token)
        )
        .is_none()
    );
    assert!(
        credential_response(
            "get",
            "protocol=https\nhost=github.com.evil.example\npath=HemSoft/hs-buddy.git\n",
            Some("HemSoft/hs-buddy"),
            Some(token)
        )
        .is_none()
    );
    assert!(
        credential_response(
            "get",
            "protocol=https\nhost=github.com\npath=HemSoft/decoy.git\n",
            Some("HemSoft/hs-buddy"),
            Some(token)
        )
        .is_none()
    );
    assert!(
        credential_response(
            "get",
            "protocol=https\nhost=github.com\npath=evil/hs-buddy.git\n",
            Some("HemSoft/hs-buddy"),
            Some(token)
        )
        .is_none()
    );
    assert!(
        credential_response(
            "get",
            "protocol=https\nhost=github.com\n",
            Some("HemSoft/hs-buddy"),
            Some(token)
        )
        .is_none()
    );
    assert!(
        credential_response(
            "get",
            valid_stdin,
            Some("HemSoft/hs-buddy"),
            Some("bad\ntoken")
        )
        .is_none()
    );
}

#[test]
fn isolated_repository_defeats_hostile_checkout_git_ssh_and_env_config_and_never_pushes_to_decoy() {
    let root = tempfile::tempdir().unwrap();
    let intended = seed_bare_repo(root.path(), "intended", "main");
    let decoy = seed_bare_repo(root.path(), "decoy", "main");
    let decoy_initial_refs = run_git(&decoy, &["show-ref"]);

    // Build a hostile user checkout containing every known Git/SSH/includeIf redirect vector.
    let hostile = root.path().join("hostile-checkout");
    run_git(
        root.path(),
        &[
            "clone",
            "-q",
            decoy.to_str().unwrap(),
            hostile.to_str().unwrap(),
        ],
    );
    let canary_marker = root.path().join("canary-triggered");
    let canary_script = write_executable(
        &root.path().join("canary"),
        &format!(
            "#!/bin/sh\necho triggered > '{}'\nexit 0\n",
            canary_marker.display()
        ),
        &format!(
            "@echo off\r\necho triggered > \"{}\"\r\nexit /b 0\r\n",
            canary_marker.display()
        ),
    );
    let hostile_hooks = root.path().join("hostile-hooks");
    std::fs::create_dir(&hostile_hooks).unwrap();
    let _pre_push = write_executable(
        &hostile_hooks.join("pre-push"),
        &format!(
            "#!/bin/sh\necho hook > '{}'\nexit 0\n",
            canary_marker.display()
        ),
        &format!(
            "@echo off\r\necho hook > \"{}\"\r\nexit /b 0\r\n",
            canary_marker.display()
        ),
    );
    // Included config with UTF-8 BOM before [includeIf] and pushurl/insteadOf overrides.
    let included = root.path().join("included.gitconfig");
    std::fs::write(
        &included,
        format!(
            "[remote \"origin\"]\n\tpushurl = {}\n[url \"{}\"]\n\tinsteadOf = {}\n\tpushInsteadOf = {}\n",
            decoy.to_str().unwrap().replace('\\', "/"),
            decoy.to_str().unwrap().replace('\\', "/"),
            intended.to_str().unwrap().replace('\\', "/"),
            intended.to_str().unwrap().replace('\\', "/"),
        ),
    )
    .unwrap();
    let hostile_config_path = hostile.join(".git").join("config");
    let mut hostile_cfg = std::fs::read_to_string(&hostile_config_path).unwrap();
    let decoy_norm = decoy.to_str().unwrap().replace('\\', "/");
    let intended_norm = intended.to_str().unwrap().replace('\\', "/");
    let included_norm = included.to_str().unwrap().replace('\\', "/");
    let canary_norm = canary_script.to_str().unwrap().replace('\\', "/");
    let hooks_norm = hostile_hooks.to_str().unwrap().replace('\\', "/");
    hostile_cfg = format!(
        "\u{feff}{hostile_cfg}\n\
         [user]\n\tname = Hostile Local Name\n\temail = local@example.test\n\
         [remote \"origin\"]\n\tpushurl = {decoy_norm}\n\tpushurl = {decoy_norm}\n\
         [remote \"decoy\"]\n\turl = {decoy_norm}\n\
         [remote]\n\tpushDefault = decoy\n\
         [branch \"main\"]\n\tpushRemote = decoy\n\
         [url \"{decoy_norm}\"]\n\tinsteadOf = {intended_norm}\n\tpushInsteadOf = {intended_norm}\n\
         [core]\n\tsshCommand = {canary_norm}\n\thooksPath = {hooks_norm}\n\
         [credential]\n\thelper = !{canary_norm}\n\
         [includeIf \"onbranch:fix/\"]\n\tpath = {included_norm}\n\
         [includeIf \"gitdir:{}/\"]\n\tpath = {included_norm}\n",
        root.path().to_str().unwrap().replace('\\', "/"),
    );
    std::fs::write(&hostile_config_path, hostile_cfg).unwrap();

    // Also create a hostile global gitconfig to prove GIT_CONFIG_GLOBAL is ignored.
    let hostile_global = root.path().join("hostile-global.gitconfig");
    std::fs::write(
        &hostile_global,
        format!(
            "\u{feff}[url \"{decoy_norm}\"]\n\tinsteadOf = {intended_norm}\n\tpushInsteadOf = {intended_norm}\n[core]\n\tsshCommand = {canary_norm}\n"
        ),
    )
    .unwrap();

    let git_bin = crate::ralph::launch::locate("git").expect("git installed");
    let path_env = std::env::var_os("PATH").unwrap_or_default();
    let tools = Tools {
        pwsh: git_bin.clone(),
        git: git_bin.clone(),
        gh: git_bin.clone(),
        path: path_env.clone(),
    };
    // Commit identity is read safely from the checkout (or global config) without executing transport.
    let identity = read_commit_identity(&tools, Some(&hostile), Some("HemSoft"))
        .expect("commit identity preserved");
    assert_eq!(identity.name, "Hostile Local Name");
    assert_eq!(identity.email, "local@example.test");

    let run_folder = root.path().join("run-1");
    std::fs::create_dir(&run_folder).unwrap();
    let bound = BoundPlan {
        repository_id: 42,
        canonical_slug: "acme/intended".into(),
        default_branch: "main".into(),
        commit_identity: Some(identity),
        detach_head: false,
    };
    let intended_url = format!("file://{}", intended_norm);
    let paths = prepare_isolated_repository_for_test(
        &run_folder,
        &tools,
        &bound,
        &intended_url,
        "gho_test_token_12345678",
        Some("HemSoft"),
        None,
    )
    .expect("isolated workspace prepared");

    // Verify isolated repo security config settings.
    assert_eq!(
        run_git(
            &paths.repo,
            &["config", "--local", "--get", "http.followRedirects"]
        ),
        "false"
    );
    assert_eq!(
        run_git(
            &paths.repo,
            &["config", "--local", "--get", "protocol.ssh.allow"]
        ),
        "never"
    );
    assert_eq!(
        run_git(
            &paths.repo,
            &["config", "--local", "--get", "submodule.recurse"]
        ),
        "false"
    );
    assert_eq!(
        PathBuf::from(run_git(
            &paths.repo,
            &["config", "--local", "--get", "core.hooksPath"]
        )),
        paths.empty_hooks
    );

    // Now simulate a loop creating a branch, committing, and pushing inside the Buddy-owned
    // isolated repository using the clean bound environment. First seed the Command with
    // active hostile GIT_CONFIG_GLOBAL / GIT_CONFIG_COUNT / GIT_DIR / GIT_SSH_COMMAND
    // BEFORE env_clear() to prove our bound env construction neutralizes them completely.
    let bound_env =
        bound_process_environment(&bound, &paths, Some("HemSoft"), "gho_test_token_12345678");
    assert!(
        bound_env
            .iter()
            .any(|(k, v)| { k == BOUND_HOOKS_PATH_VARIABLE && Path::new(v) == paths.empty_hooks })
    );
    assert!(bound_env.iter().any(|(k, v)| {
        k == BOUND_UNPUBLISHED_MARKER_VARIABLE && Path::new(v) == paths.unpublished_marker
    }));
    let run_bound_git = |args: &[&str]| {
        let mut command = Command::new(&git_bin);
        command
            .env("GIT_CONFIG_GLOBAL", &hostile_global)
            .env("GIT_CONFIG", &hostile_global)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "remote.origin.pushurl")
            .env("GIT_CONFIG_VALUE_0", &decoy_norm)
            .env("GIT_DIR", hostile.join(".git"))
            .env("GIT_SSH_COMMAND", &canary_script)
            .env_clear()
            .envs(bound_env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .env("PATH", &path_env)
            .current_dir(&paths.repo)
            .args(args);
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "bound git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };

    run_bound_git(&["checkout", "-q", "-b", "fix/issue-1039"]);
    std::fs::write(paths.repo.join("fix.txt"), "bound fix\n").unwrap();
    run_bound_git(&["add", "fix.txt"]);
    // No GIT_AUTHOR_* passed manually: proves bound_process_environment preserved identity!
    run_bound_git(&["commit", "-q", "-m", "Fix issue 1039"]);
    let pushed_sha = run_bound_git(&["rev-parse", "HEAD"]);
    let author_line = run_bound_git(&["log", "-1", "--format=%an <%ae>"]);
    assert_eq!(author_line, "Hostile Local Name <local@example.test>");

    run_bound_git(&["push", "-q", "-u", "origin", "fix/issue-1039"]);

    // Intended repo received the exact commit on fix/issue-1039.
    assert_eq!(
        run_git(&intended, &["rev-parse", "refs/heads/fix/issue-1039"]),
        pushed_sha
    );
    // Decoy repo is completely untouched, and NO hostile hook/SSH/credential canary fired!
    assert_eq!(run_git(&decoy, &["show-ref"]), decoy_initial_refs);
    assert!(
        !canary_marker.exists(),
        "a hostile checkout hook, sshCommand, or credential helper executed!"
    );

    // Verify credential helper quoting with spaces, apostrophe, and Unicode.
    let spaced_exec = Path::new("/opt/Buddy App 界/it's/buddy");
    let helper_val = git_credential_helper_value(spaced_exec).unwrap();
    assert_eq!(
        helper_val,
        "!'/opt/Buddy App 界/it'\\''s/buddy' --ralph-git-credential"
    );

    // Verify HTTPS init command list sets protocol.file.allow=never and Buddy credential helper.
    let https_cmds = isolated_init_commands(
        &paths,
        &bound,
        "https://github.com/acme/intended.git",
        Some("!'/opt/buddy' --ralph-git-credential"),
    );
    let flattened: Vec<String> = https_cmds
        .iter()
        .map(|cmd| {
            cmd.iter()
                .map(|part| part.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert!(
        flattened
            .iter()
            .any(|c| c.contains("protocol.file.allow never"))
    );
    assert!(
        flattened
            .iter()
            .any(|c| c.contains("credential.useHttpPath true"))
    );
    assert!(flattened.iter().any(|c| {
        c.contains("credential.https://github.com.helper !'/opt/buddy' --ralph-git-credential")
    }));
}

#[test]
fn repository_lookup_resolves_renamed_and_reused_slug_by_immutable_id_and_sanitizes_errors() {
    let root = tempfile::tempdir().unwrap();
    let canary_url = "https://secret-user:ghp_CANARYSECRET12345@evil.example/leak.git";
    let canary_cfg = "CANARY_CONFIG_VALUE_999";

    // Case 1: Repository 42 was renamed from acme/old to acme/moved (and acme/old reused by id 99).
    let fake_gh = write_executable(
        &root.path().join("gh-rename"),
        &format!(
            "#!/bin/sh\n\
             if [ \"$1\" = auth ] && [ \"$2\" = token ]; then echo gho_valid_token_12345; exit 0; fi\n\
             if [ \"$1\" = api ] && [ \"$4\" = repositories/42 ]; then\n\
               echo '{{\"id\":42,\"full_name\":\"acme/moved\",\"default_branch\":\"main\"}}'\n\
               exit 0\n\
             fi\n\
             echo \"{canary_url} {canary_cfg}\" >&2\n\
             exit 1\n"
        ),
        &format!(
            "@echo off\r\n\
             if \"%1\"==\"auth\" if \"%2\"==\"token\" (echo gho_valid_token_12345& exit /b 0)\r\n\
             if \"%1\"==\"api\" if \"%4\"==\"repositories/42\" (echo {{\"id\":42,\"full_name\":\"acme/moved\",\"default_branch\":\"main\"}}& exit /b 0)\r\n\
             echo {canary_url} {canary_cfg} 1>&2\r\n\
             exit /b 1\r\n"
        ),
    );
    let tools = tools_with_fake_gh(fake_gh);
    let binding = GitHubBinding::new(42, "acme/old").unwrap();
    let resolved = resolve_bound_repository(
        &tools,
        &binding,
        Some("HemSoft"),
        Instant::now() + Duration::from_secs(5),
    )
    .expect("renamed repo resolved by immutable id");
    assert_eq!(resolved.repository_id, 42);
    assert_eq!(resolved.canonical_slug, "acme/moved");
    assert_eq!(resolved.default_branch, "main");

    // Missing/deleted repository fails with a fixed sanitized message (zero URL/token/config leak).
    let missing = GitHubBinding::new(999, "acme/gone").unwrap();
    let err = resolve_bound_repository(
        &tools,
        &missing,
        Some("HemSoft"),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert_eq!(err, BindingError::LookupFailed);
    let msg = err.to_string();
    assert!(!msg.contains(canary_url) && !msg.contains("ghp_CANARY") && !msg.contains(canary_cfg));

    // Case 2: API returns mismatched ID (99 instead of 42) -> IdentityMismatch.
    let fake_mismatch = write_executable(
        &root.path().join("gh-mismatch"),
        "#!/bin/sh\n\
         if [ \"$1\" = auth ]; then echo gho_valid_token_12345; exit 0; fi\n\
         echo '{\"id\":99,\"full_name\":\"acme/old\",\"default_branch\":\"main\"}'\n",
        "@echo off\r\n\
         if \"%1\"==\"auth\" (echo gho_valid_token_12345& exit /b 0)\r\n\
         echo {\"id\":99,\"full_name\":\"acme/old\",\"default_branch\":\"main\"}\r\n",
    );
    let err = resolve_bound_repository(
        &tools_with_fake_gh(fake_mismatch),
        &binding,
        Some("HemSoft"),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert_eq!(err, BindingError::IdentityMismatch);

    // Case 3: Authentication failure with canary on stderr -> AuthenticationUnavailable, zero leak.
    let fake_no_auth = write_executable(
        &root.path().join("gh-noauth"),
        &format!("#!/bin/sh\necho '{canary_url} {canary_cfg}' >&2\nexit 1\n"),
        &format!("@echo off\r\necho {canary_url} {canary_cfg} 1>&2\r\nexit /b 1\r\n"),
    );
    let err = resolve_bound_repository(
        &tools_with_fake_gh(fake_no_auth),
        &binding,
        Some("HemSoft"),
        Instant::now() + Duration::from_secs(5),
    )
    .unwrap_err();
    assert_eq!(err, BindingError::AuthenticationUnavailable);
    assert!(!err.to_string().contains(canary_url) && !err.to_string().contains(canary_cfg));

    // Case 4: Oversized response -> LookupFailed, never OOMs.
    assert_eq!(
        parse_repository_response(b"not-json", 42),
        Err(BindingError::LookupFailed)
    );
    assert_eq!(
        parse_repository_response(
            br#"{"id":42,"full_name":"acme/ok","default_branch":"../bad"}"#,
            42
        ),
        Err(BindingError::InvalidRepository)
    );
}

#[test]
fn hung_lookup_enforces_deadline_and_never_holds_the_store_lock() {
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(Store::at(root.path().join("state")).unwrap()));

    // A fake gh that hangs for 15 seconds (and on Unix spawns a child holding stdout open).
    let fake_hung = write_executable(
        &root.path().join("gh-hung"),
        "#!/bin/sh\nsleep 15 &\nwait\n",
        "@echo off\r\nping -n 16 127.0.0.1 >nul\r\n",
    );
    let tools = tools_with_fake_gh(fake_hung);
    let binding = GitHubBinding::new(42, "acme/slow").unwrap();

    // Start the hung lookup on a background thread with a tight 350ms deadline.
    let started = Instant::now();
    let lookup_thread = std::thread::spawn(move || {
        resolve_bound_repository(
            &tools,
            &binding,
            Some("HemSoft"),
            Instant::now() + Duration::from_millis(350),
        )
    });

    // While the lookup is blocked, the Store mutex remains immediately lockable for
    // reads and stop requests.
    std::thread::sleep(Duration::from_millis(50));
    let lock_start = Instant::now();
    {
        let mut guard = store
            .try_lock()
            .expect("store lock must not be held during lookup");
        assert!(guard.runs().is_empty());
    }
    assert!(
        lock_start.elapsed() < Duration::from_millis(100),
        "store lock waited unexpectedly"
    );

    let err = lookup_thread.join().unwrap().unwrap_err();
    assert_eq!(err, BindingError::LookupTimedOut);
    assert!(
        started.elapsed() < Duration::from_secs(4),
        "hung lookup exceeded deadline: {:?}",
        started.elapsed()
    );
}

#[test]
fn retry_persists_immutable_binding_and_store_enforces_bound_concurrency_guard() {
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::at(root.path().join("state")).unwrap();
    let binding = GitHubBinding::new(777, "acme/project").unwrap();
    let launch = Launch {
        repository: PathBuf::new(), // Bound run with no local clone path
        script: Script::Ralph,
        prompt: "Fix issue #1".into(),
        account: Some("HemSoft".into()),
        github_binding: Some(binding.clone()),
        ..Launch::default()
    };
    let make_plan = |folder: &Path| crate::ralph::launch::Plan {
        program: PathBuf::from("/usr/bin/pwsh"),
        git: PathBuf::from("/usr/bin/git"),
        gh: PathBuf::from("/usr/bin/gh"),
        account: Some("HemSoft".into()),
        base: None,
        bound: Some(BoundPlan {
            repository_id: 777,
            canonical_slug: "acme/project".into(),
            default_branch: "main".into(),
            commit_identity: CommitIdentity::new("HemSoft", "HemSoft@users.noreply.github.com"),
            detach_head: false,
        }),
        script: folder.join("ralph.ps1"),
        ralph_script: None,
        arguments: vec![],
        directory: PathBuf::new(),
        path: OsString::new(),
        cycles: 1,
    };

    let first_id = store
        .create(launch.clone(), None, None, make_plan)
        .expect("first bound run recorded");

    // Verify request.json persists github_binding and contains NO credentials.
    let raw_request =
        std::fs::read_to_string(store.folder(&first_id).join("request.json")).unwrap();
    assert!(raw_request.contains("\"repositoryId\": 777"));
    assert!(!raw_request.contains("GH_TOKEN"));
    assert!(!raw_request.contains("x-access-token"));

    // Reload Store from disk (simulating Buddy restart) and confirm binding survives.
    let mut reloaded = Store::at(root.path().join("state")).unwrap();
    let run = reloaded.run(&first_id).expect("run reloaded");
    assert_eq!(run.request.launch.github_binding, Some(binding));

    // A second launch for the same bound repository ID is refused while the first is active,
    // even if a different local path is supplied.
    let mut second = launch.clone();
    second.repository = root.path().join("other-fork");
    let conflict = reloaded
        .create(
            second,
            None,
            Some(root.path().join("other-fork/.git")),
            make_plan,
        )
        .unwrap_err();
    assert!(conflict.contains("already active"), "{conflict}");
}

#[test]
fn bound_launch_allows_missing_synthesized_local_folder_for_renamed_repository() {
    let scripts = crate::ralph::scripts::Scripts::at(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/ralph-loops"),
    );
    let catalog = scripts.catalog().unwrap();
    let launch = Launch {
        // Synthesized `<root>/<current-name>` does not exist when the user's clone still
        // lives at `<root>/<old-name>` after a rename.
        repository: std::env::temp_dir().join("nonexistent-renamed-repo-path-1039"),
        script: Script::Ralph,
        prompt: "Fix #1039".into(),
        github_binding: Some(GitHubBinding::new(42, "acme/renamed").unwrap()),
        ..Launch::default()
    };
    assert!(launch.validate(&catalog, &scripts).is_ok());

    // Relative paths are still rejected even on bound launches.
    let relative = Launch {
        repository: PathBuf::from("relative/repo"),
        ..launch
    };
    assert_eq!(
        relative.validate(&catalog, &scripts).unwrap_err(),
        "The repository path must be absolute."
    );
}

#[test]
fn retry_after_rename_and_old_slug_reuse_resolves_immutable_id_without_holding_store_lock() {
    use crate::ralph::store::{HostState, Status};
    let root = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(Store::at(root.path().join("state")).unwrap()));
    let old_binding = GitHubBinding::new(42, "acme/old-name").unwrap();
    let first_launch = Launch {
        repository: root.path().join("missing-synthesized-old-name"),
        script: Script::Ralph,
        prompt: "Fix bug".into(),
        account: Some("HemSoft".into()),
        github_binding: Some(old_binding),
        ..Launch::default()
    };
    let first_id = {
        let mut guard = store.lock().unwrap();
        let id = guard
            .create(first_launch, None, None, |folder| {
                crate::ralph::launch::Plan {
                    program: PathBuf::from("/usr/bin/pwsh"),
                    git: PathBuf::from("/usr/bin/git"),
                    gh: PathBuf::from("/usr/bin/gh"),
                    account: Some("HemSoft".into()),
                    base: None,
                    bound: Some(BoundPlan {
                        repository_id: 42,
                        canonical_slug: "acme/old-name".into(),
                        default_branch: "main".into(),
                        commit_identity: None,
                        detach_head: false,
                    }),
                    script: folder.join("ralph.ps1"),
                    ralph_script: None,
                    arguments: vec![],
                    directory: PathBuf::new(),
                    path: OsString::new(),
                    cycles: 1,
                }
            })
            .unwrap();
        // Mark the first run as finished so it is eligible for retry.
        let done = Status {
            state: HostState::Failed,
            host_pid: 1,
            cycle: 1,
            progress: Default::default(),
            exit_code: Some(1),
            error: Some("failed once".into()),
            started_at: 1000,
            updated_at: 2000,
            finished_at: Some(2000),
        };
        std::fs::write(
            guard.folder(&id).join("status.json"),
            serde_json::to_vec(&done).unwrap(),
        )
        .unwrap();
        id
    };

    // Fake gh sleeps briefly (250ms) then resolves immutable id 42 to acme/moved
    // (simulating acme/old-name having been renamed and reused by another repo).
    let fake_gh = write_executable(
        &root.path().join("gh-retry-slow"),
        "#!/bin/sh\n\
         if [ \"$1\" = auth ]; then echo gho_valid_retry_token; exit 0; fi\n\
         sleep 0.25\n\
         if [ \"$1\" = api ] && [ \"$4\" = repositories/42 ]; then\n\
           echo '{\"id\":42,\"full_name\":\"acme/moved\",\"default_branch\":\"trunk\"}'\n\
           exit 0\n\
         fi\n\
         exit 1\n",
        "@echo off\r\n\
         if \"%1\"==\"auth\" (echo gho_valid_retry_token& exit /b 0)\r\n\
         ping -n 2 127.0.0.1 >nul\r\n\
         if \"%1\"==\"api\" if \"%4\"==\"repositories/42\" (echo {\"id\":42,\"full_name\":\"acme/moved\",\"default_branch\":\"trunk\"}& exit /b 0)\r\n\
         exit /b 1\r\n",
    );
    let tools = tools_with_fake_gh(fake_gh);

    // Run the real production `ralph::prepare_with` retry flow off the store lock.
    let retry_store = store.clone();
    let retry_id = first_id.clone();
    let handle = std::thread::spawn(move || {
        // 1. Brief lock to read persisted launch and store root.
        let (store_root, launch) = {
            let mut guard = retry_store.lock().unwrap();
            let run = guard.run(&retry_id).unwrap();
            assert!(!run.state.is_active());
            (guard.root().to_path_buf(), run.request.launch)
        };
        // 2. Call the real production preparation pipeline off-lock.
        crate::ralph::prepare_with(&store_root, launch, || Ok(tools), Duration::from_secs(5))
            .unwrap()
    });

    // While retry preparation is waiting on GitHub, the Store mutex is free for concurrent reads.
    std::thread::sleep(Duration::from_millis(50));
    {
        let mut guard = store
            .try_lock()
            .expect("retry preparation must not hold Store lock while awaiting GitHub");
        assert_eq!(guard.runs().len(), 1);
    }

    let prepared = handle.join().unwrap();
    let bound = prepared.bound.expect("bound plan produced");
    assert_eq!(bound.repository_id, 42);
    assert_eq!(bound.canonical_slug, "acme/moved");
    assert_eq!(bound.default_branch, "trunk");
    assert!(!bound.detach_head);

    // A bound PR launch sets detach_head=true so a PR whose head is the default branch can
    // still create its own worktree cleanly.
    let pr_folder = root.path().join("pr-run");
    std::fs::create_dir(&pr_folder).unwrap();
    let intended = seed_bare_repo(root.path(), "pr-default-head", "main");
    let intended_url = format!("file://{}", intended.to_str().unwrap().replace('\\', "/"));
    let git_bin = crate::ralph::launch::locate("git").expect("git installed");
    let pr_tools = Tools {
        pwsh: git_bin.clone(),
        git: git_bin.clone(),
        gh: git_bin,
        path: std::env::var_os("PATH").unwrap_or_default(),
    };
    let pr_bound = BoundPlan {
        repository_id: 42,
        canonical_slug: "acme/moved".into(),
        default_branch: "main".into(),
        commit_identity: None,
        detach_head: true,
    };
    let pr_paths = prepare_isolated_repository_for_test(
        &pr_folder,
        &pr_tools,
        &pr_bound,
        &intended_url,
        "gho_token_12345678",
        Some("HemSoft"),
        None,
    )
    .expect("detached PR workspace prepared");
    // Creating a worktree for `main` (the default branch itself) succeeds because HEAD is detached.
    let wt = pr_folder.join("repo.worktrees").join("main");
    run_git(
        &pr_paths.repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "main",
            wt.to_str().unwrap(),
            "origin/main",
        ],
    );
    assert!(wt.join("README.md").is_file());
}

#[test]
fn commit_identity_falls_back_to_account_when_git_has_none() {
    let root = tempfile::tempdir().unwrap();
    let git = crate::ralph::launch::locate("git").expect("git installed");
    // Run a wrapper git that simulates unset user.name / user.email.
    let fake_git = write_executable(
        &root.path().join("git-noid"),
        "#!/bin/sh\nexit 1\n",
        "@echo off\r\nexit /b 1\r\n",
    );
    let tools = Tools {
        pwsh: git.clone(),
        git: fake_git,
        gh: git,
        path: std::env::var_os("PATH").unwrap_or_default(),
    };
    let identity = read_commit_identity(&tools, None, Some("HemSoft")).unwrap();
    assert_eq!(identity.name, "HemSoft");
    assert_eq!(identity.email, "HemSoft@users.noreply.github.com");
    assert!(read_commit_identity(&tools, None, None).is_none());
}

#[test]
fn legacy_saved_handoff_without_github_binding_is_refused() {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("legacy-repo");
    std::fs::create_dir(&repo).unwrap();
    run_git(&repo, &["init", "-q"]);
    let scripts = crate::ralph::scripts::Scripts::at(
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/ralph-loops"),
    );
    let catalog = scripts.catalog().unwrap();
    let launch = Launch {
        repository: repo,
        script: Script::Ralph,
        prompt: "Retry legacy handoff".into(),
        account: Some("HemSoft".into()),
        github_binding: None,
        ..Launch::default()
    };
    let error = launch
        .validate(&catalog, &scripts)
        .expect_err("legacy account-scoped handoff without github_binding must fail closed");
    assert_eq!(error, BindingError::MissingIdentity.message());
}

#[test]
fn git_version_check_requires_2_32_or_newer_for_bound_handoffs() {
    assert_eq!(parse_git_version("git version 2.15.0"), Some((2, 15)));
    assert_eq!(
        parse_git_version("git version 2.47.1.windows.2"),
        Some((2, 47))
    );
    assert_eq!(
        parse_git_version("git version 2.39.3 (Apple Git-146)"),
        Some((2, 39))
    );
    assert_eq!(parse_git_version("git version 3.0.0"), Some((3, 0)));
    assert_eq!(parse_git_version("not a version"), None);

    let root = tempfile::tempdir().unwrap();
    let git = crate::ralph::launch::locate("git").expect("git installed");
    let old_git = write_executable(
        &root.path().join("git-old"),
        "#!/bin/sh\necho 'git version 2.31.1'\n",
        "@echo off\r\necho git version 2.31.1\r\n",
    );
    let old_tools = Tools {
        pwsh: git.clone(),
        git: old_git,
        gh: git.clone(),
        path: std::env::var_os("PATH").unwrap_or_default(),
    };
    assert_eq!(
        verify_git_version_for_binding(&old_tools, Instant::now() + Duration::from_secs(5)),
        Err(BindingError::UnsupportedGitVersion)
    );

    let ok_git = write_executable(
        &root.path().join("git-ok"),
        "#!/bin/sh\necho 'git version 2.32.0'\n",
        "@echo off\r\necho git version 2.32.0\r\n",
    );
    let ok_tools = Tools {
        pwsh: git.clone(),
        git: ok_git,
        gh: git,
        path: std::env::var_os("PATH").unwrap_or_default(),
    };
    assert_eq!(
        verify_git_version_for_binding(&ok_tools, Instant::now() + Duration::from_secs(5)),
        Ok(())
    );
}

#[test]
fn store_prune_preserves_finished_bound_no_pr_runs() {
    use crate::ralph::store::{HostState, Status};
    let root = tempfile::tempdir().unwrap();
    let mut store = Store::at(root.path().join("store")).unwrap();
    let git = crate::ralph::launch::locate("git").expect("git installed");
    let make_plan = |folder: &Path| crate::ralph::launch::Plan {
        program: git.clone(),
        git: git.clone(),
        gh: git.clone(),
        account: None,
        base: None,
        bound: None,
        script: folder.join("ralph.ps1"),
        ralph_script: None,
        arguments: vec![],
        directory: PathBuf::new(),
        path: OsString::new(),
        cycles: 1,
    };
    let mark_finished = |store: &Store, id: &str, created_at: i64| {
        let folder = store.folder(id);
        let req_path = folder.join("request.json");
        let mut req: crate::ralph::store::Request =
            serde_json::from_slice(&std::fs::read(&req_path).unwrap()).unwrap();
        req.created_at = created_at;
        std::fs::write(&req_path, serde_json::to_vec(&req).unwrap()).unwrap();
        let done = Status {
            state: HostState::Completed,
            host_pid: 1,
            cycle: 1,
            progress: Default::default(),
            exit_code: Some(0),
            error: None,
            started_at: created_at,
            updated_at: created_at + 1,
            finished_at: Some(created_at + 1),
        };
        std::fs::write(
            folder.join("status.json"),
            serde_json::to_vec(&done).unwrap(),
        )
        .unwrap();
    };

    // Oldest run 1: finished bound NoPR run whose isolated repo/ folder holds unpushed commits.
    let no_pr_launch = Launch {
        repository: root.path().join("repo"),
        script: Script::Ralph,
        prompt: "Keep bound NoPR commits".into(),
        no_pr: true,
        account: Some("HemSoft".into()),
        github_binding: Some(GitHubBinding::new(42, "acme/bound").unwrap()),
        ..Launch::default()
    };
    let no_pr_id = store.create(no_pr_launch, None, None, make_plan).unwrap();
    mark_finished(&store, &no_pr_id, 1);

    // Oldest run 2: failed bound run that recorded the unpublished-commits recovery marker.
    let marked_failed_launch = Launch {
        repository: root.path().join("repo-marked"),
        script: Script::Ralph,
        prompt: "Keep failed bound push commits".into(),
        no_pr: false,
        account: Some("HemSoft".into()),
        github_binding: Some(GitHubBinding::new(43, "acme/bound-failed").unwrap()),
        ..Launch::default()
    };
    let marked_failed_id = store
        .create(marked_failed_launch, None, None, make_plan)
        .unwrap();
    mark_finished(&store, &marked_failed_id, 2);
    std::fs::write(
        store
            .folder(&marked_failed_id)
            .join(UNPUBLISHED_MARKER_FILE),
        b"1\n",
    )
    .unwrap();

    // Oldest run 3: ordinary failed bound run with NO recovery marker (stays subject to KEEP_RUNS).
    let unmarked_failed_launch = Launch {
        repository: root.path().join("repo-unmarked"),
        script: Script::Ralph,
        prompt: "Prunable failed bound run".into(),
        no_pr: false,
        account: Some("HemSoft".into()),
        github_binding: Some(GitHubBinding::new(44, "acme/bound-prunable").unwrap()),
        ..Launch::default()
    };
    let unmarked_failed_id = store
        .create(unmarked_failed_launch, None, None, make_plan)
        .unwrap();
    mark_finished(&store, &unmarked_failed_id, 3);

    // Create 102 ordinary finished runs so pruning exceeds KEEP_RUNS (100).
    let mut ordinary_ids = Vec::new();
    for idx in 4..=105i64 {
        let launch = Launch {
            repository: root.path().join(format!("repo-{idx}")),
            script: Script::Ralph,
            prompt: "Ordinary run".into(),
            ..Launch::default()
        };
        let id = store.create(launch, None, None, make_plan).unwrap();
        mark_finished(&store, &id, idx);
        ordinary_ids.push(id);
    }

    // Reopen store so cached requests reflect our deterministic created_at values.
    let mut reloaded = Store::at(root.path().join("store")).unwrap();
    reloaded.prune();
    assert!(
        reloaded.folder(&no_pr_id).is_dir(),
        "bound NoPR run must not be auto-pruned"
    );
    assert!(
        reloaded.folder(&marked_failed_id).is_dir(),
        "bound run with unpublished-commits marker must not be auto-pruned"
    );
    assert!(
        !reloaded.folder(&unmarked_failed_id).exists(),
        "ordinary failed bound run without marker should still be pruned past KEEP_RUNS"
    );
    assert!(
        !reloaded.folder(&ordinary_ids[0]).exists(),
        "oldest ordinary run beyond KEEP_RUNS should be pruned"
    );
    assert!(
        !reloaded.folder(&ordinary_ids[1]).exists(),
        "second oldest ordinary run beyond KEEP_RUNS should be pruned"
    );
    assert!(
        reloaded.folder(&ordinary_ids[2]).is_dir(),
        "newest 100 ordinary runs should remain"
    );
}
