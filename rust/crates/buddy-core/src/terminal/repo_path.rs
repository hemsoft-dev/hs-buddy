//! Local repository clone discovery matching Electron's `terminalHandlers.ts`
//! (`repoRoot`, org folder candidate mapping, standard `github`/`repos`/
//! `projects`/`source/repos` roots, and git-remote-verified `~/.agents/<repo>`
//! with `ssh -G` alias resolution).
use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const SSH_CONFIG_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SSH_CONFIG_BYTES: usize = 64 * 1024;
const SSH_CACHE_TTL: Duration = Duration::from_secs(60);
const SSH_CACHE_MAX_ENTRIES: usize = 128;

type SshHostCache = HashMap<String, (Instant, Option<String>)>;

fn ssh_host_cache() -> &'static Mutex<SshHostCache> {
    static CACHE: OnceLock<Mutex<SshHostCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Generates organization folder name candidates from `owner`, matching
/// Electron's `getOrgCandidates` in `src/utils/terminalPathUtils.ts`.
pub fn org_candidates(owner: &str) -> Vec<String> {
    let mut candidates = Vec::with_capacity(4);
    let mut push_unique = |candidate: String| {
        if !candidate.is_empty() && !candidates.contains(&candidate) {
            candidates.push(candidate);
        }
    };
    let capitalize = |value: &str| -> String {
        let mut chars = value.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().chain(chars).collect(),
            None => String::new(),
        }
    };
    push_unique(owner.to_string());
    if let Some(dash_idx) = owner.find('-')
        && dash_idx > 0
    {
        let short = &owner[..dash_idx];
        push_unique(short.to_string());
        push_unique(capitalize(short));
    }
    push_unique(capitalize(owner));
    candidates
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedGitRemote {
    host: String,
    owner: String,
    repo: String,
    uses_ssh: bool,
}

fn parse_git_remote(remote: &str) -> Option<ParsedGitRemote> {
    let value = remote.trim().trim_end_matches(['/', '\\']);
    if value.is_empty() {
        return None;
    }
    let bytes = value.as_bytes();
    if bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
    {
        return None;
    }

    let (host, repo_path, uses_ssh) = if let Some((scheme, rest)) = value.split_once("://") {
        let scheme_lower = scheme.to_ascii_lowercase();
        if !matches!(scheme_lower.as_str(), "https" | "http" | "ssh" | "git") {
            return None;
        }
        let (authority, path) = rest.split_once('/')?;
        let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
        let host = host_port
            .strip_prefix('[')
            .and_then(|s| s.split_once(']').map(|(h, _)| h))
            .unwrap_or_else(|| host_port.split_once(':').map_or(host_port, |(h, _)| h));
        (host, path, scheme_lower == "ssh")
    } else {
        let (host_part, path) = value.split_once(':')?;
        if host_part.contains('/') || host_part.contains('\\') {
            return None;
        }
        let host = host_part.rsplit_once('@').map_or(host_part, |(_, h)| h);
        (host, path, true)
    };

    if host.is_empty() {
        return None;
    }
    let mut parts = repo_path.split('/').filter(|part| !part.is_empty());
    let owner = parts.next()?;
    let raw_repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let repo = raw_repo
        .strip_suffix(".git")
        .or_else(|| raw_repo.strip_suffix(".GIT"))
        .unwrap_or(raw_repo);
    if owner.is_empty() || repo.is_empty() {
        return None;
    }
    Some(ParsedGitRemote {
        host: host.to_string(),
        owner: owner.to_string(),
        repo: repo.to_string(),
        uses_ssh,
    })
}

fn valid_ssh_host_alias(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && !host.starts_with('-')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn parse_configured_ssh_hostname(config_output: &str) -> Option<String> {
    for line in config_output.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once(char::is_whitespace) else {
            continue;
        };
        if key.eq_ignore_ascii_case("hostname") {
            let hostname = value.trim();
            if !hostname.is_empty() {
                return Some(hostname.to_string());
            }
        }
    }
    None
}

fn resolve_ssh_hostname(host: &str) -> Option<String> {
    if !valid_ssh_host_alias(host) {
        return None;
    }
    let key = host.to_ascii_lowercase();
    let now = Instant::now();
    {
        let cache = ssh_host_cache()
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some((cached_at, value)) = cache.get(&key)
            && now.duration_since(*cached_at) < SSH_CACHE_TTL
        {
            return value.clone();
        }
    }
    let resolved = query_ssh_hostname(host);
    let mut cache = ssh_host_cache()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if cache.len() >= SSH_CACHE_MAX_ENTRIES {
        cache.retain(|_, (ts, _)| now.duration_since(*ts) < SSH_CACHE_TTL);
        if cache.len() >= SSH_CACHE_MAX_ENTRIES {
            cache.clear();
        }
    }
    cache.insert(key, (now, resolved.clone()));
    resolved
}

fn query_ssh_hostname(host: &str) -> Option<String> {
    let mut command = Command::new("ssh");
    command
        .arg("-G")
        .arg(host)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout
            .take(MAX_SSH_CONFIG_BYTES as u64)
            .read_to_end(&mut buf);
        let _ = tx.send(buf);
    });
    let output = match rx.recv_timeout(SSH_CONFIG_TIMEOUT) {
        Ok(buf) => buf,
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
    };
    let deadline = Instant::now() + Duration::from_millis(250);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    if !status.is_some_and(|s| s.success()) {
        return None;
    }
    let text = String::from_utf8_lossy(&output);
    parse_configured_ssh_hostname(&text)
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= 100
        && !matches!(segment, "." | "..")
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn contained_dir(root: &Path, candidate: PathBuf) -> Option<PathBuf> {
    if !candidate.is_dir() {
        return None;
    }
    let canon_root = std::fs::canonicalize(root).ok()?;
    let canon_candidate = std::fs::canonicalize(&candidate).ok()?;
    canon_candidate
        .starts_with(&canon_root)
        .then_some(candidate)
}

/// Verify that `<dir>/.git/config` declares a remote URL pointing to `owner/name`
/// (case-insensitive), resolving SSH host aliases via `ssh -G` when needed.
fn git_remote_matches_repo(dir: &Path, owner: &str, name: &str) -> bool {
    git_remote_matches_repo_with_resolver(dir, owner, name, resolve_ssh_hostname)
}

fn git_remote_matches_repo_with_resolver(
    dir: &Path,
    owner: &str,
    name: &str,
    mut resolve_host: impl FnMut(&str) -> Option<String>,
) -> bool {
    let git_path = dir.join(".git");
    let config_path = if git_path.is_dir() {
        git_path.join("config")
    } else if git_path.is_file() {
        // Handle git worktree `.git` pointer file (`gitdir: <path>`).
        let Ok(pointer) = std::fs::read_to_string(&git_path) else {
            return false;
        };
        let Some(target) = pointer
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))
            .map(str::trim)
        else {
            return false;
        };
        let target_path = PathBuf::from(target);
        let resolved = if target_path.is_absolute() {
            target_path
        } else {
            dir.join(target_path)
        };
        let common = resolved.join("commondir");
        if let Ok(common_rel) = std::fs::read_to_string(common) {
            let rel = common_rel.trim();
            let base = if Path::new(rel).is_absolute() {
                PathBuf::from(rel)
            } else {
                resolved.join(rel)
            };
            base.join("config")
        } else {
            resolved.join("config")
        }
    } else {
        return false;
    };

    let Ok(config) = std::fs::read_to_string(config_path) else {
        return false;
    };
    for line in config.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("url") {
            continue;
        }
        let Some(parsed) = parse_git_remote(value) else {
            continue;
        };
        if !parsed.owner.eq_ignore_ascii_case(owner) || !parsed.repo.eq_ignore_ascii_case(name) {
            continue;
        }
        if parsed.host.eq_ignore_ascii_case("github.com") {
            return true;
        }
        if parsed.uses_ssh
            && valid_ssh_host_alias(&parsed.host)
            && resolve_host(&parsed.host)
                .is_some_and(|resolved| resolved.eq_ignore_ascii_case("github.com"))
        {
            return true;
        }
    }
    false
}

/// Resolve the local clone path for `owner/name`.
///
/// Order:
/// 1. Existing directory under `configured_root` (`<root>/<name>` or `<root>/<owner>/<name>`).
/// 2. Existing directory under `extra_roots` and standard roots (`C..F:\github` on Windows,
///    `~/github`, `~/repos`, `~/projects`, `~/source/repos`).
/// 3. Existing directory at `<home>/.agents/<name>` whose `.git/config` remote matches `owner/name`.
/// 4. If no existing clone is found on disk, returns `configured_root/<name>` when configured.
pub fn resolve_repository_path(
    owner: &str,
    name: &str,
    configured_root: Option<&Path>,
    home: Option<&Path>,
    extra_roots: &[PathBuf],
) -> Option<PathBuf> {
    if !valid_segment(owner) || !valid_segment(name) {
        return None;
    }

    let org_folders = org_candidates(owner);

    // 1. Selected account's configured repo root (existing directory first).
    if let Some(root) = configured_root {
        if let Some(found) = contained_dir(root, root.join(name)) {
            return Some(found);
        }
        for org in &org_folders {
            if let Some(found) = contained_dir(root, root.join(org).join(name)) {
                return Some(found);
            }
        }
    }

    // 2. Standard search roots (plus caller-supplied test roots).
    let mut search_roots: Vec<PathBuf> = extra_roots.to_vec();
    #[cfg(windows)]
    for drive in ["C:\\github", "D:\\github", "E:\\github", "F:\\github"] {
        search_roots.push(PathBuf::from(drive));
    }
    if let Some(home_dir) = home {
        for rel in ["github", "repos", "projects", "source/repos"] {
            search_roots.push(home_dir.join(rel));
        }
    }

    for root in &search_roots {
        if !root.is_dir() {
            continue;
        }
        for org in &org_folders {
            if let Some(found) = contained_dir(root, root.join(org).join(name)) {
                return Some(found);
            }
        }
        if let Some(found) = contained_dir(root, root.join(name)) {
            return Some(found);
        }
    }

    // 3. Git-remote-verified `~/.agents/<repo>`.
    if let Some(home_dir) = home {
        let agents_root = home_dir.join(".agents");
        let candidate = agents_root.join(name);
        if let Some(found) = contained_dir(&agents_root, candidate)
            && git_remote_matches_repo(&found, owner, name)
        {
            return Some(found);
        }
    }

    // 4. Preserve configured-root fallback path even if not cloned yet.
    configured_root.map(|root| root.join(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_configured_root_standard_roots_and_remote_verified_agents_clone() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let configured = temp.path().join("custom");
        std::fs::create_dir_all(configured.join("alpha")).unwrap();
        std::fs::create_dir_all(home.join("github/team/beta")).unwrap();
        std::fs::create_dir_all(home.join("projects/gamma")).unwrap();

        // Configured root wins when clone exists.
        assert_eq!(
            resolve_repository_path("team", "alpha", Some(&configured), Some(&home), &[]),
            Some(configured.join("alpha"))
        );

        // Falls through to ~/github/<owner>/<name> and ~/projects/<name>.
        assert_eq!(
            resolve_repository_path("team", "beta", Some(&configured), Some(&home), &[]),
            Some(home.join("github/team/beta"))
        );
        assert_eq!(
            resolve_repository_path("team", "gamma", None, Some(&home), &[]),
            Some(home.join("projects/gamma"))
        );

        // ~/.agents/<repo> requires matching git remote URL.
        let agents_repo = home.join(".agents/delta");
        std::fs::create_dir_all(agents_repo.join(".git")).unwrap();
        std::fs::write(
            agents_repo.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github.com:other/delta.git\n",
        )
        .unwrap();
        assert_eq!(
            resolve_repository_path("team", "delta", None, Some(&home), &[]),
            None
        );

        std::fs::write(
            agents_repo.join(".git/config"),
            "[remote \"origin\"]\n\turl = https://github.com/Team/Delta.git\n",
        )
        .unwrap();
        assert_eq!(
            resolve_repository_path("team", "delta", None, Some(&home), &[]),
            Some(agents_repo)
        );

        // Rejects path traversal.
        assert_eq!(
            resolve_repository_path("../evil", "alpha", Some(&configured), Some(&home), &[]),
            None
        );
        assert_eq!(
            resolve_repository_path("team", "..", Some(&configured), Some(&home), &[]),
            None
        );
    }

    #[test]
    fn org_candidates_match_electrons_rules() {
        assert_eq!(
            org_candidates("hemsoft-dev"),
            vec!["hemsoft-dev", "hemsoft", "Hemsoft", "Hemsoft-dev"]
        );
        assert_eq!(org_candidates("acme"), vec!["acme", "Acme"]);
        assert_eq!(org_candidates("Contoso"), vec!["Contoso"]);
    }

    #[test]
    fn resolves_org_alias_folder_under_standard_and_configured_roots() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let configured = temp.path().join("custom");
        std::fs::create_dir_all(home.join("github/Acme/widget")).unwrap();
        std::fs::create_dir_all(configured.join("Contoso/service")).unwrap();

        let found_standard =
            resolve_repository_path("acme-dev", "widget", None, Some(&home), &[]).unwrap();
        assert_eq!(
            std::fs::canonicalize(found_standard).unwrap(),
            std::fs::canonicalize(home.join("github/Acme/widget")).unwrap()
        );
        let found_configured = resolve_repository_path(
            "contoso-cloud",
            "service",
            Some(&configured),
            Some(&home),
            &[],
        )
        .unwrap();
        assert_eq!(
            std::fs::canonicalize(found_configured).unwrap(),
            std::fs::canonicalize(configured.join("Contoso/service")).unwrap()
        );
    }

    #[test]
    fn git_remote_matches_ssh_host_aliases_via_resolved_hostname() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("widget");
        std::fs::create_dir_all(repo_dir.join(".git")).unwrap();

        // SCP-like SSH host alias resolving to github.com matches.
        std::fs::write(
            repo_dir.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@github-personal1:acme-dev/widget.git\n",
        )
        .unwrap();
        assert!(git_remote_matches_repo_with_resolver(
            &repo_dir,
            "acme-dev",
            "widget",
            |host| (host == "github-personal1").then(|| "github.com".into())
        ));
        assert!(!git_remote_matches_repo_with_resolver(
            &repo_dir,
            "acme-dev",
            "widget",
            |_| Some("gitlab.example.test".into())
        ));

        // ssh:// URL with port and host alias resolves cleanly.
        std::fs::write(
            repo_dir.join(".git/config"),
            "[remote \"origin\"]\n\turl = ssh://git@github-work:22/acme-dev/widget.git\n",
        )
        .unwrap();
        assert!(git_remote_matches_repo_with_resolver(
            &repo_dir,
            "acme-dev",
            "widget",
            |host| (host == "github-work").then(|| "github.com".into())
        ));

        // Host alias starting with '-' is rejected before invoking the resolver.
        std::fs::write(
            repo_dir.join(".git/config"),
            "[remote \"origin\"]\n\turl = git@-oProxyCommand=bad:acme-dev/widget.git\n",
        )
        .unwrap();
        let mut called = false;
        assert!(!git_remote_matches_repo_with_resolver(
            &repo_dir,
            "acme-dev",
            "widget",
            |_| {
                called = true;
                Some("github.com".into())
            }
        ));
        assert!(!called);

        // ssh -G output parser extracts the configured hostname.
        assert_eq!(
            parse_configured_ssh_hostname("user git\nhostname github.com\nport 22\n").as_deref(),
            Some("github.com")
        );
        assert_eq!(parse_configured_ssh_hostname("user git\nport 22\n"), None);
    }
}
