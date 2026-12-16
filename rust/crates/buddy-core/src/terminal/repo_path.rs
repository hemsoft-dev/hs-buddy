//! Local repository clone discovery matching Electron's `terminalHandlers.ts`
//! (`repoRoot`, standard `github`/`repos`/`projects`/`source/repos` roots, and
//! git-remote-verified `~/.agents/<repo>`).
use std::path::{Path, PathBuf};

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
/// (case-insensitive) without executing external git commands.
fn git_remote_matches_repo(dir: &Path, owner: &str, name: &str) -> bool {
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
    let expected = format!("{owner}/{name}").to_ascii_lowercase();
    for line in config.lines() {
        let trimmed = line.trim();
        let Some((key, value)) = trimmed.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("url") {
            continue;
        }
        let raw = value.trim().trim_end_matches('/');
        let raw = raw.strip_suffix(".git").unwrap_or(raw);
        let lower = raw.to_ascii_lowercase();
        let github_match = lower == format!("https://github.com/{expected}")
            || lower == format!("http://github.com/{expected}")
            || lower == format!("git@github.com:{expected}")
            || lower == format!("ssh://git@github.com/{expected}")
            || lower
                .strip_prefix("https://")
                .or_else(|| lower.strip_prefix("http://"))
                .or_else(|| lower.strip_prefix("ssh://"))
                .is_some_and(|rest| {
                    rest.split_once('@')
                        .is_some_and(|(_, host_path)| host_path == format!("github.com/{expected}"))
                });
        if github_match {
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

    // 1. Selected account's configured repo root (existing directory first).
    if let Some(root) = configured_root {
        for candidate in [root.join(name), root.join(owner).join(name)] {
            if let Some(found) = contained_dir(root, candidate) {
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
        for candidate in [root.join(owner).join(name), root.join(name)] {
            if let Some(found) = contained_dir(root, candidate) {
                return Some(found);
            }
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
}
