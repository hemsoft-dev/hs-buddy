//! A GitHub handoff binds its loop to one GitHub repository.
//!
//! A pull request or issue handoff names the repository it came from
//! (`Launch::github_repository`). Before such a loop starts, every place its
//! work could be published must be that repository:
//!
//! - **R1.** Every remote Git's push-remote resolution can pick in the
//!   checkout counts: origin, which the bundled scripts fetch from and push
//!   to (`git push -u origin` in ralph.ps1), and every remote a push without
//!   one could use (`git push --force-with-lease` in ralph-pr.ps1 and the
//!   agents' own pushes): the ones `remote.pushDefault` and each branch's
//!   `pushRemote` and `remote` name. Every fetch URL and every push URL of
//!   each of those remotes must be the handoff's repository (push URLs honour
//!   `pushurl` and `pushInsteadOf`; Git pushes to all of them). A branch
//!   tracking `.` pushes into the checkout itself and is allowed. Per-worktree
//!   configuration could override all of this inside a loop's worktree, so a
//!   checkout with it enabled is refused.
//! - **R2.** "The same repository" is GitHub's repository identity, not slug
//!   text: every slug is resolved through GitHub as the run's account, which
//!   follows rename and transfer redirects, and the ids are compared. A URL
//!   is GitHub's only when its host is: an SSH host, `github.com` included,
//!   counts only when `ssh -G` resolves it to GitHub, as the push will.
//! - **R3.** A slug whose identity cannot be resolved (offline, no access,
//!   not found) refuses the launch, saying why. A launch typed into the form
//!   (no handoff repository) is not bound and keeps its earlier checks only.
//! - **R4.** The binding is part of the recorded launch, so Retry checks it
//!   again.
//! - **R5.** The check reads the configuration Git applies on the branch the
//!   checkout is on, and a loop works on another branch in another worktree.
//!   So no configuration file Git reads for the checkout (system, global in
//!   both its places, local, worktree, and every file they include, followed
//!   recursively whatever its condition) may hold a branch-conditional
//!   include (`includeIf "onbranch:…"`), nor reach remote, url, branch or
//!   push settings through a location-conditional one (`includeIf
//!   "gitdir:…"`), whose answer differs in a loop's worktree. The files'
//!   section headers are read directly: Git's effective configuration omits
//!   inactive includes.
//! - **R6.** The repository id resolved at the first launch is recorded with
//!   it (`Launch::github_repository_id`). A retry compares the remotes' ids
//!   with that id and never resolves the bound slug again, so a slug reused
//!   by another repository since cannot take the binding over. A launch
//!   recorded without an id resolves it once, and the retry records it.
//!
//! Messages never show a URL or a configuration value: they can hold a
//! token. They name the configuration key, the file or the `owner/repo`.
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Which of a remote's URLs a [`RemoteUrl`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Fetch,
    Push,
}

/// One URL a fetch or push from the checkout could use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteUrl {
    /// The remote's name, never shown.
    pub remote: String,
    /// The configuration key that makes a push reach the remote (`origin`
    /// for origin itself), which messages name instead of the remote.
    pub selector: String,
    pub direction: Direction,
    pub url: String,
}

impl RemoteUrl {
    fn describe(&self) -> String {
        let direction = match self.direction {
            Direction::Fetch => "fetch",
            Direction::Push => "push",
        };
        if self.selector == "origin" {
            format!("origin's {direction} URL")
        } else {
            format!("the {direction} URL of the remote {} names", self.selector)
        }
    }
}

const NO_ORIGIN: &str =
    "This repository has no origin remote. Ralph loops work on the GitHub repository origin names.";
const UNBOUND_HINT: &str = "or launch the loop from the form without the GitHub handoff.";

/// Every URL R1 covers, read through `git`, which runs Git in the checkout
/// with the given arguments and returns its trimmed output, or `None` when
/// Git fails or prints nothing.
pub fn publish_urls(git: impl Fn(&[&str]) -> Option<String>) -> Result<Vec<RemoteUrl>, String> {
    if git(&["config", "--bool", "--get", "extensions.worktreeConfig"]).as_deref() == Some("true") {
        return Err(format!(
            "This checkout has per-worktree Git configuration enabled (extensions.worktreeConfig), so a loop's worktree could push somewhere Buddy cannot check. Disable it, {UNBOUND_HINT}"
        ));
    }
    // Git's push-remote resolution: branch.<name>.pushRemote, then
    // remote.pushDefault, then branch.<name>.remote, then origin. Each remote
    // is kept with the key that selects it; the values are never shown.
    let mut selected = vec![("origin".to_owned(), "origin".to_owned())];
    if let Some(remote) = git(&["config", "--get", "remote.pushDefault"]) {
        selected.push(("remote.pushDefault".into(), remote));
    }
    if let Some(lines) = git(&[
        "config",
        "--get-regexp",
        r"^branch\..*\.(pushremote|remote)$",
    ]) {
        selected.extend(
            lines
                .lines()
                .filter_map(|line| line.split_once(' '))
                .map(|(key, remote)| (key.to_owned(), remote.trim().to_owned())),
        );
    }
    let mut seen = BTreeSet::new();
    let mut urls = Vec::new();
    for (selector, remote) in selected {
        // `.` is the checkout itself: nothing leaves the machine.
        if remote == "." || !seen.insert(remote.clone()) {
            continue;
        }
        for direction in [Direction::Fetch, Direction::Push] {
            let mut arguments = vec!["remote", "get-url"];
            if direction == Direction::Push {
                arguments.push("--push");
            }
            arguments.extend(["--all", "--", remote.as_str()]);
            let found = git(&arguments).ok_or_else(|| {
                if selector == "origin" {
                    NO_ORIGIN.to_owned()
                } else {
                    format!(
                        "A push here could use the remote {selector} names, which has no URL Buddy can check. Fix {selector}, {UNBOUND_HINT}"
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
                        selector: selector.clone(),
                        direction,
                        url: url.to_owned(),
                    }),
            );
        }
    }
    Ok(urls)
}

/// The GitHub `owner/repo` `url` names, or `None` for anything else. An SSH
/// host, `github.com` included, counts only when `resolve` (`ssh -G`) maps
/// it to GitHub, as SSH will when Git pushes.
pub fn github_slug(url: &str, resolve: impl Fn(&str) -> Option<String>) -> Option<String> {
    let remote = crate::crew::project::parse_remote(url)?;
    let host = if remote.ssh {
        resolve(&remote.host)?
    } else {
        remote.host.clone()
    };
    crate::crew::project::github_host(&host).then_some(remote.slug)
}

/// R1 to R3 and R6 over `urls`: `parse` gives the GitHub `owner/repo` a URL
/// names (or `None` for anything else) and `identify` resolves a slug to
/// GitHub's repository id as the run's account. `recorded` is the id an
/// earlier launch of this binding resolved; without one, `expected` is
/// resolved. Returns the bound id, to record with the launch.
pub fn require_bound(
    expected: &str,
    recorded: Option<u64>,
    urls: &[RemoteUrl],
    parse: impl Fn(&str) -> Option<String>,
    mut identify: impl FnMut(&str) -> Result<u64, String>,
) -> Result<u64, String> {
    for direction in [Direction::Fetch, Direction::Push] {
        if !urls
            .iter()
            .any(|url| url.selector == "origin" && url.direction == direction)
        {
            return Err(NO_ORIGIN.into());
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
    let wanted = match recorded {
        Some(id) => id,
        None => resolve(expected).map_err(|why| {
            format!("Buddy could not confirm {expected} on GitHub as this run's account ({why}), so the loop was not started.")
        })?,
    };
    for url in urls {
        let what = url.describe();
        let slug = parse(&url.url).ok_or_else(|| {
            format!(
                "{} is not a GitHub repository Buddy can confirm. A loop for {expected} must fetch from and push to {expected} only.",
                capitalized(&what)
            )
        })?;
        let id = resolve(&slug).map_err(|why| {
            format!("Buddy could not confirm {what} ({slug}) on GitHub as this run's account ({why}), so the loop was not started.")
        })?;
        if id != wanted {
            let since = if recorded.is_some() {
                " (the repository this loop was first launched for)"
            } else {
                ""
            };
            return Err(format!(
                "{} is {slug}, not {expected}{since}. Choose the clone of {expected}, or fix its remotes: a loop here could push its branch and pull request to another repository.",
                capitalized(&what)
            ));
        }
    }
    Ok(wanted)
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Git's own limit on nested includes.
const INCLUDE_DEPTH: usize = 10;

/// The configuration files Git reads for the checkout, R5's starting points:
/// the system file and both global ones as `git var` names them (Git 2.42
/// and later; otherwise the usual global places), the repository's own and
/// its worktree file, and every file `git config --list --show-origin`
/// reports, which includes the active includes on older Git too. Missing
/// files are kept: they are skipped when read.
pub fn config_files(repository: &Path, git: impl Fn(&[&str]) -> Option<String>) -> Vec<PathBuf> {
    let absolute = |path: &str| {
        let path = PathBuf::from(path);
        lexical(&if path.is_absolute() {
            path
        } else {
            repository.join(path)
        })
    };
    let mut files = Vec::new();
    for scope in ["GIT_CONFIG_SYSTEM", "GIT_CONFIG_GLOBAL"] {
        match git(&["var", scope]) {
            Some(paths) => files.extend(paths.lines().map(str::trim).map(&absolute)),
            None if scope == "GIT_CONFIG_GLOBAL" => {
                if let Some(home) = home() {
                    files.push(home.join(".gitconfig"));
                    let xdg = std::env::var_os("XDG_CONFIG_HOME")
                        .map(PathBuf::from)
                        .filter(|path| path.is_absolute())
                        .unwrap_or_else(|| home.join(".config"));
                    files.push(xdg.join("git").join("config"));
                }
            }
            None => {}
        }
    }
    if let Some(common) = git(&["rev-parse", "--git-common-dir"]) {
        files.push(absolute(&common).join("config"));
    }
    if let Some(own) = git(&["rev-parse", "--git-dir"]) {
        files.push(absolute(&own).join("config.worktree"));
    }
    if let Some(listing) = git(&["config", "--list", "--show-origin", "-z"]) {
        // Records are `origin NUL key LF value NUL`.
        files.extend(
            listing
                .split('\0')
                .step_by(2)
                .filter_map(|origin| origin.strip_prefix("file:"))
                .map(absolute),
        );
    }
    let mut seen = BTreeSet::new();
    files.retain(|file| seen.insert(file.clone()));
    files
}

/// `path` with `.` and `..` folded away, so a file has one name to show and
/// to remember. A `..` at the start is kept.
fn lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !matches!(out.components().next_back(), Some(Component::Normal(_))) || !out.pop()
                {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Git's home for `~/` in include paths.
pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .or_else(|| std::env::var_os("USERPROFILE").filter(|home| !home.is_empty()))
        .map(PathBuf::from)
}

/// R5 over `files` and everything they include, `~/` meaning `home`.
pub fn require_unconditional(files: &[PathBuf], home: Option<&Path>) -> Result<(), String> {
    let mut scanned = BTreeSet::new();
    for file in files {
        scan(file, 0, false, home, &mut scanned)?;
    }
    Ok(())
}

/// A section header, `[name "sub"]`, `[name.sub]` or `[name]`, and what
/// follows it on the line.
fn header(line: &str) -> Option<(String, String, &str)> {
    let rest = line.strip_prefix('[')?;
    let close = if let Some(quote) = rest.find('"') {
        // The subsection may hold `]`; the header ends after its closing quote.
        let mut escaped = false;
        let end = rest[quote + 1..].char_indices().find_map(|(index, ch)| {
            let found = !escaped && ch == '"';
            escaped = !escaped && ch == '\\';
            found.then_some(quote + 1 + index)
        })?;
        end + rest[end..].find(']')?
    } else {
        rest.find(']')?
    };
    let inside = &rest[..close];
    let after = &rest[close + 1..];
    let (name, sub) = match inside.split_once(char::is_whitespace) {
        Some((name, sub)) => {
            let sub = sub.trim();
            let sub = sub
                .strip_prefix('"')
                .and_then(|sub| sub.strip_suffix('"'))?;
            (name, sub.replace("\\\"", "\"").replace("\\\\", "\\"))
        }
        None => match inside.split_once('.') {
            Some((name, sub)) => (name, sub.to_owned()),
            None => (inside, String::new()),
        },
    };
    Some((name.trim().to_ascii_lowercase(), sub, after))
}

/// A `path = value` line's value, unquoted and without a trailing comment.
fn include_path(line: &str) -> Option<String> {
    let (key, value) = line.split_once('=')?;
    if !key.trim().eq_ignore_ascii_case("path") {
        return None;
    }
    let mut out = String::new();
    let (mut quoted, mut chars) = (false, value.trim().chars());
    while let Some(ch) = chars.next() {
        match ch {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => {}
            },
            '#' | ';' if !quoted => break,
            _ => out.push(ch),
        }
    }
    let out = out.trim().to_owned();
    (!out.is_empty()).then_some(out)
}

fn scan(
    file: &Path,
    depth: usize,
    located: bool,
    home: Option<&Path>,
    scanned: &mut BTreeSet<(PathBuf, bool)>,
) -> Result<(), String> {
    let shown = file.display();
    if depth > INCLUDE_DEPTH {
        return Err(format!(
            "The Git configuration file {shown} is included more than {INCLUDE_DEPTH} levels deep, so Buddy cannot check where a loop would push. Simplify the includes, {UNBOUND_HINT}"
        ));
    }
    if !scanned.insert((file.to_path_buf(), located)) {
        return Ok(());
    }
    let text = match std::fs::read(file) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        // Git skips an include that does not exist.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {
            return Err(format!(
                "Buddy could not read the Git configuration file {shown}, so it cannot check where a loop would push. Make it readable, {UNBOUND_HINT}"
            ));
        }
    };
    // (section, subsection) of the lines being read.
    let mut section = (String::new(), String::new());
    for raw in text.lines() {
        let mut line = raw.trim();
        if line.starts_with('[') {
            let Some((name, sub, after)) = header(line) else {
                continue;
            };
            section = (name, sub);
            let (name, sub) = (&section.0, &section.1);
            if name == "includeif" && sub.starts_with("onbranch:") {
                return Err(format!(
                    "The Git configuration file {shown} has a branch-conditional include (includeIf \"onbranch:\"). It can change where a push goes on a loop's branch only, which Buddy cannot check before the loop starts. Remove it, {UNBOUND_HINT}"
                ));
            }
            if located && matches!(name.as_str(), "remote" | "url" | "branch" | "push") {
                return Err(format!(
                    "The Git configuration file {shown} sets remote, url, branch or push settings through a location-conditional include (includeIf \"gitdir:\"), which can differ in a loop's worktree. Move them out of that include, {UNBOUND_HINT}"
                ));
            }
            line = after.trim();
        }
        let (name, sub) = (&section.0, &section.1);
        let condition = match name.as_str() {
            "include" => Some(false),
            "includeif" => Some(sub.starts_with("gitdir:") || sub.starts_with("gitdir/i:")),
            _ => None,
        };
        let (Some(conditional), Some(path)) = (condition, include_path(line)) else {
            continue;
        };
        let target = match path.strip_prefix("~/") {
            Some(rest) => match home {
                Some(home) => home.join(rest),
                None => continue,
            },
            None if Path::new(&path).is_absolute() => PathBuf::from(&path),
            None => file
                .parent()
                .map(|parent| parent.join(&path))
                .unwrap_or_else(|| PathBuf::from(&path)),
        };
        scan(
            &lexical(&target),
            depth + 1,
            located || conditional,
            home,
            scanned,
        )?;
    }
    Ok(())
}
