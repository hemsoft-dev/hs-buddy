//! A GitHub handoff binds its loop to one GitHub repository.
//!
//! A pull request or issue handoff names the repository it came from
//! (`Launch::github_repository`). Before such a loop starts, every place its
//! work could be published must be that repository:
//!
//! - **R1.** Every remote Git's push-remote resolution can pick in the
//!   checkout must resolve to the handoff's repository: origin, which the
//!   bundled scripts fetch from and push to (`git push -u origin` in
//!   ralph.ps1), and every remote a push without one could use
//!   (`git push --force-with-lease` in ralph-pr.ps1 and the agents' own
//!   pushes): `remote.pushDefault` and each branch's `pushRemote` and
//!   `remote`. For origin both its fetch and its push URLs count (the push URL
//!   honours `remote.origin.pushurl` and `pushInsteadOf`); for the others,
//!   their push URLs. Every URL of a remote counts, as Git pushes to all of
//!   them. A branch tracking `.` pushes into the checkout itself and is
//!   allowed. Per-worktree configuration could override any of this inside a
//!   loop's worktree, so a checkout with it enabled is refused.
//! - **R2.** "The same repository" is GitHub's repository identity, not slug
//!   text: every slug is resolved through GitHub as the run's account, which
//!   follows rename and transfer redirects, and the ids are compared. A clone
//!   of a renamed or transferred repository whose URL still has the old name
//!   passes.
//! - **R3.** A slug whose identity cannot be resolved (offline, no access,
//!   not found) refuses the launch, saying why. A launch typed into the form
//!   (no handoff repository) is not bound and keeps its earlier checks only.
//! - **R4.** The binding is part of the recorded launch, so Retry checks it
//!   again.
//!
//! URLs are never shown: they can hold a token. Messages name the remote and
//! the slug only.
use std::collections::BTreeMap;

/// Which of a remote's URLs a [`RemoteUrl`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Fetch,
    Push,
}

/// One URL a fetch or push from the checkout could use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    pub remote: String,
    pub direction: Direction,
    pub url: String,
}

impl RemoteUrl {
    fn describe(&self) -> String {
        let direction = match self.direction {
            Direction::Fetch => "fetch",
            Direction::Push => "push",
        };
        if self.remote == "origin" {
            format!("origin's {direction} URL")
        } else {
            format!("the {direction} URL of remote '{}'", self.remote)
        }
    }
}

/// Every URL R1 covers, read through `git`, which runs Git in the checkout
/// with the given arguments and returns its trimmed output, or `None` when
/// Git fails or prints nothing.
pub fn publish_urls(git: impl Fn(&[&str]) -> Option<String>) -> Result<Vec<RemoteUrl>, String> {
    if git(&["config", "--bool", "--get", "extensions.worktreeConfig"]).as_deref() == Some("true") {
        return Err(
            "This checkout has per-worktree Git configuration enabled (extensions.worktreeConfig), so a loop's worktree could push somewhere Buddy cannot check. Disable it, or launch the loop from the form without the GitHub handoff."
                .into(),
        );
    }
    // Git's push-remote resolution: branch.<name>.pushRemote, then
    // remote.pushDefault, then branch.<name>.remote, then origin.
    let mut remotes = vec!["origin".to_owned()];
    if let Some(remote) = git(&["config", "--get", "remote.pushDefault"]) {
        remotes.push(remote);
    }
    if let Some(lines) = git(&[
        "config",
        "--get-regexp",
        r"^branch\..*\.(pushremote|remote)$",
    ]) {
        remotes.extend(
            lines
                .lines()
                .filter_map(|line| line.split_once(' '))
                .map(|(_, remote)| remote.trim().to_owned()),
        );
    }
    let mut seen = std::collections::BTreeSet::new();
    let mut urls = Vec::new();
    for remote in remotes {
        // `.` is the checkout itself: nothing leaves the machine.
        if remote == "." || !seen.insert(remote.clone()) {
            continue;
        }
        let directions: &[Direction] = if remote == "origin" {
            &[Direction::Fetch, Direction::Push]
        } else {
            &[Direction::Push]
        };
        for &direction in directions {
            let mut arguments = vec!["remote", "get-url"];
            if direction == Direction::Push {
                arguments.push("--push");
            }
            arguments.extend(["--all", "--", remote.as_str()]);
            let found = git(&arguments).ok_or_else(|| {
                if remote == "origin" {
                    "This repository has no origin remote. Ralph loops work on the GitHub repository origin names.".to_owned()
                } else {
                    format!(
                        "A push here could use remote '{remote}' (remote.pushDefault or a branch's pushRemote or remote), which has no URL Buddy can check. Fix the Git configuration, then launch again."
                    )
                }
            })?;
            urls.extend(
                found
                    .lines()
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .map(|url| RemoteUrl {
                        remote: remote.clone(),
                        direction,
                        url: url.to_owned(),
                    }),
            );
        }
    }
    Ok(urls)
}

/// R1 to R3 over `urls`: `parse` gives the GitHub `owner/repo` a URL names
/// (or `None` for anything else) and `identify` resolves a slug to GitHub's
/// repository id as the run's account.
pub fn require_bound(
    expected: &str,
    urls: &[RemoteUrl],
    parse: impl Fn(&str) -> Option<String>,
    mut identify: impl FnMut(&str) -> Result<u64, String>,
) -> Result<(), String> {
    for direction in [Direction::Fetch, Direction::Push] {
        if !urls
            .iter()
            .any(|url| url.remote == "origin" && url.direction == direction)
        {
            return Err(
                "This repository has no origin remote. Ralph loops work on the GitHub repository origin names."
                    .into(),
            );
        }
    }
    let mut ids = BTreeMap::new();
    let mut resolve = |slug: &str| -> Result<u64, String> {
        let key = slug.to_ascii_lowercase();
        if let Some(id) = ids.get(&key) {
            return Ok(*id);
        }
        let id = identify(slug)?;
        ids.insert(key, id);
        Ok(id)
    };
    let wanted = resolve(expected).map_err(|why| {
        format!("Buddy could not confirm {expected} on GitHub as this run's account ({why}), so the loop was not started.")
    })?;
    for url in urls {
        let what = url.describe();
        let slug = parse(&url.url).ok_or_else(|| {
            format!(
                "{} is not a GitHub repository. A loop for {expected} must fetch from and push to {expected} only.",
                capitalized(&what)
            )
        })?;
        let id = resolve(&slug).map_err(|why| {
            format!("Buddy could not confirm {what} ({slug}) on GitHub as this run's account ({why}), so the loop was not started.")
        })?;
        if id != wanted {
            return Err(format!(
                "{} is {slug}, not {expected}. Choose the clone of {expected}, or fix its remotes: a loop here could push its branch and pull request to {slug}.",
                capitalized(&what)
            ));
        }
    }
    Ok(())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}
