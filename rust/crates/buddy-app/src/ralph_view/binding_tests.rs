//! R1 to R6 of `buddy_core::ralph::binding`, with the Git reader run against
//! real repositories and GitHub's identity lookup and the SSH resolver
//! injected. Kept in the app's test binary so they run where the core
//! library's tests cannot.
use buddy_core::ralph::binding::{
    Direction, RemoteUrl, config_files, github_slug, publish_urls, require_bound,
    require_unconditional,
};
use buddy_core::ralph::launch::Launch;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

/// A token-bearing URL or value never appears in a message.
const SECRET: &str = "ghp_fixture_secret";

/// GitHub as the run's account sees it: `old/name` was renamed to
/// `owner/repo`, `moved/repo` was transferred to it, `fork/repo` is another
/// repository and `gone/repo` cannot be resolved.
fn identify(slug: &str) -> Result<u64, String> {
    match slug.to_ascii_lowercase().as_str() {
        "owner/repo" | "old/name" | "moved/repo" => Ok(1),
        "fork/repo" => Ok(2),
        "owner/other" => Ok(3),
        _ => Err("HTTP 404: Not Found".into()),
    }
}

/// A GitHub URL's slug; anything else is not GitHub.
fn parse(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .map(|rest| rest.rsplit('@').next().unwrap_or(rest))
        .or_else(|| url.strip_prefix("git@github.com:"))?;
    let slug = rest.strip_prefix("github.com/").or(Some(rest))?;
    let slug = slug.strip_suffix(".git").unwrap_or(slug);
    (url.contains("github.com") && slug.split('/').count() == 2).then(|| slug.to_owned())
}

fn selector(remote: &str) -> String {
    if remote == "origin" {
        "origin".into()
    } else {
        format!("branch.{remote}.pushremote")
    }
}

fn url(remote: &str, direction: Direction, slug: &str) -> RemoteUrl {
    RemoteUrl {
        remote: remote.into(),
        selector: selector(remote),
        direction,
        url: format!("https://x-access-token:{SECRET}@github.com/{slug}.git"),
    }
}

fn origin(fetch: &str, push: &str) -> Vec<RemoteUrl> {
    vec![
        url("origin", Direction::Fetch, fetch),
        url("origin", Direction::Push, push),
    ]
}

#[test]
fn the_binding_holds_only_when_every_url_is_the_handoffs_repository() {
    use Direction::{Fetch, Push};
    let local = RemoteUrl {
        url: "/srv/mirror.git".into(),
        ..url("origin", Push, "owner/repo")
    };
    let with = |mut urls: Vec<RemoteUrl>, extra: RemoteUrl| {
        urls.push(extra);
        urls
    };
    // (case, URLs, None when it holds or a fragment of the refusal)
    let cases: Vec<(&str, Vec<RemoteUrl>, Option<&str>)> = vec![
        ("same", origin("owner/repo", "owner/repo"), None),
        ("case", origin("Owner/Repo", "OWNER/repo"), None),
        ("renamed clone", origin("old/name", "old/name"), None),
        (
            "transferred clone",
            origin("moved/repo", "owner/repo"),
            None,
        ),
        (
            "pushurl to a fork",
            origin("owner/repo", "fork/repo"),
            Some("Origin's push URL is fork/repo"),
        ),
        (
            "fetch from a fork",
            origin("fork/repo", "owner/repo"),
            Some("Origin's fetch URL is fork/repo"),
        ),
        (
            "second pushurl",
            with(
                origin("owner/repo", "owner/repo"),
                url("origin", Push, "owner/other"),
            ),
            Some("Origin's push URL is owner/other"),
        ),
        (
            "push remote",
            with(
                origin("owner/repo", "owner/repo"),
                url("upstream", Push, "fork/repo"),
            ),
            Some("The push URL of the remote branch.upstream.pushremote names is fork/repo"),
        ),
        (
            "push remote's fetch URL",
            with(
                origin("owner/repo", "owner/repo"),
                url("upstream", Fetch, "fork/repo"),
            ),
            Some("The fetch URL of the remote branch.upstream.pushremote names is fork/repo"),
        ),
        (
            "push remote renamed",
            with(
                origin("owner/repo", "owner/repo"),
                url("upstream", Push, "old/name"),
            ),
            None,
        ),
        (
            "local push URL",
            with(origin("owner/repo", "owner/repo"), local),
            Some("is not a GitHub repository"),
        ),
        (
            "unresolvable remote",
            origin("owner/repo", "gone/repo"),
            Some("could not confirm origin's push URL (gone/repo)"),
        ),
        (
            "no origin push",
            vec![url("origin", Fetch, "owner/repo")],
            Some("no origin remote"),
        ),
        ("no URLs", Vec::new(), Some("no origin remote")),
    ];
    for (case, urls, refusal) in cases {
        let result = require_bound("owner/repo", None, &urls, parse, identify);
        match refusal {
            None => assert_eq!(result, Ok(1), "case {case}: should hold"),
            Some(fragment) => {
                let message = result.expect_err(case);
                assert!(message.contains(fragment), "case {case}: wrong refusal");
                assert!(!message.contains(SECRET), "case {case}: a URL was shown");
            }
        }
    }
    // R3: the handoff's own repository must resolve.
    let message = require_bound(
        "gone/repo",
        None,
        &origin("gone/repo", "gone/repo"),
        parse,
        identify,
    )
    .unwrap_err();
    assert!(message.contains("could not confirm gone/repo"));
    assert!(message.contains("HTTP 404"));
}

/// R6: a retry compares with the id its first launch recorded and never
/// resolves the bound slug again, so a slug another repository took over
/// since cannot take the binding over.
#[test]
fn a_retry_keeps_the_repository_its_first_launch_resolved() {
    // First launch: owner/repo is id 1, recorded with the run.
    let first = require_bound(
        "owner/repo",
        None,
        &origin("old/name", "old/name"),
        parse,
        identify,
    );
    assert_eq!(first, Ok(1));
    // Since then the slug was reused by another repository (id 9). The
    // clone still uses the slug, so its URLs now resolve to 9.
    let replaced = |slug: &str| -> Result<u64, String> {
        assert!(!slug.eq_ignore_ascii_case("old/name"), "unexpected slug");
        match slug.to_ascii_lowercase().as_str() {
            "owner/repo" => Ok(9),
            _ => Err("HTTP 404: Not Found".into()),
        }
    };
    let urls = origin("owner/repo", "owner/repo");
    let refused = require_bound("owner/repo", Some(1), &urls, parse, replaced).unwrap_err();
    assert!(refused.contains("first launched for"), "retry refusal");
    // Without the recorded id the slug would be resolved again, and pass.
    assert_eq!(
        require_bound("owner/repo", None, &urls, parse, replaced),
        Ok(9)
    );
    // The bound slug itself is never asked for with a recorded id.
    let mut asked = Vec::new();
    let held = require_bound(
        "owner/repo",
        Some(1),
        &origin("old/name", "moved/repo"),
        parse,
        |slug| {
            asked.push(slug.to_owned());
            identify(slug)
        },
    );
    assert_eq!(held, Ok(1));
    assert_eq!(asked, vec!["old/name".to_owned(), "moved/repo".to_owned()]);
}

/// R2: an SSH host, `github.com` included, is GitHub's only when `ssh -G`
/// resolves it to GitHub; an HTTPS host is read as written.
#[test]
fn an_ssh_host_counts_only_where_ssh_resolves_it() {
    let honest = |host: &str| Some(if host == "work" { "github.com" } else { host }.to_owned());
    let redirected = |host: &str| {
        Some(
            if host == "github.com" {
                "git.example.net"
            } else {
                host
            }
            .to_owned(),
        )
    };
    let missing = |_: &str| None;
    for url in [
        "git@github.com:owner/repo.git",
        "ssh://git@github.com/owner/repo.git",
        "git@work:owner/repo.git",
    ] {
        assert_eq!(
            github_slug(url, honest).as_deref(),
            Some("owner/repo"),
            "honest ssh"
        );
        assert_eq!(github_slug(url, missing), None, "unresolved ssh host");
    }
    assert_eq!(
        github_slug("git@github.com:owner/repo.git", redirected),
        None
    );
    assert_eq!(
        github_slug("ssh://git@github.com/owner/repo", redirected),
        None
    );
    // HTTPS goes to the host it names; SSH configuration does not apply.
    assert_eq!(
        github_slug("https://github.com/owner/repo.git", redirected).as_deref(),
        Some("owner/repo")
    );
    assert_eq!(
        github_slug("https://git.example.net/owner/repo", honest),
        None
    );
    assert_eq!(github_slug("/srv/mirror.git", honest), None);
}

/// xorshift64*: deterministic per seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[(self.next() % items.len() as u64) as usize]
    }
}

/// Seeded sets of remotes, URLs and recorded ids: the check holds exactly
/// when origin has both a fetch and a push URL, every URL names a GitHub
/// repository, and every slug resolves to the bound id, which is the
/// recorded one when there is one (R6) and the handoff's otherwise. The
/// bound slug is never asked for when an id is recorded, GitHub is asked at
/// most once per slug, and no message shows a URL.
#[test]
fn the_binding_matches_its_invariants_over_seeded_remotes() {
    const SLUGS: &[&str] = &[
        "owner/repo",
        "Owner/Repo",
        "old/name",
        "moved/repo",
        "fork/repo",
        "owner/other",
        "gone/repo",
    ];
    const REMOTES: &[&str] = &["origin", "origin", "upstream", "fork"];
    for seed in 1..=96u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let expected = *rng.pick(&["owner/repo", "old/name", "gone/repo"]);
        let recorded = *rng.pick(&[None, None, Some(1), Some(2)]);
        let count = (rng.next() % 6) as usize;
        let urls: Vec<RemoteUrl> = (0..count)
            .map(|_| {
                let remote = *rng.pick(REMOTES);
                let direction = if rng.next().is_multiple_of(2) {
                    Direction::Fetch
                } else {
                    Direction::Push
                };
                if rng.next().is_multiple_of(9) {
                    RemoteUrl {
                        url: format!("https://{SECRET}@gitlab.example/owner/repo"),
                        ..url(remote, direction, "owner/repo")
                    }
                } else {
                    url(remote, direction, rng.pick(SLUGS))
                }
            })
            .collect();
        let mut asked = BTreeMap::<String, u32>::new();
        let result = require_bound(expected, recorded, &urls, parse, |slug| {
            *asked.entry(slug.to_ascii_lowercase()).or_default() += 1;
            identify(slug)
        });
        let has = |direction| {
            urls.iter()
                .any(|url| url.selector == "origin" && url.direction == direction)
        };
        let wanted = recorded.or_else(|| identify(expected).ok());
        let holds = has(Direction::Fetch)
            && has(Direction::Push)
            && wanted.is_some()
            && urls
                .iter()
                .all(|url| parse(&url.url).is_some_and(|slug| identify(&slug).ok() == wanted));
        assert_eq!(
            result.is_ok(),
            holds,
            "seed {seed}: R1-R3/R6 oracle disagrees"
        );
        if let Ok(id) = &result {
            assert_eq!(Some(*id), wanted, "seed {seed}: bound id");
        }
        assert!(
            asked.values().all(|&count| count == 1),
            "seed {seed}: a slug was resolved twice"
        );
        if recorded.is_some() {
            let bound_asked_as_remote = urls
                .iter()
                .any(|url| parse(&url.url).is_some_and(|slug| slug.eq_ignore_ascii_case(expected)));
            assert!(
                bound_asked_as_remote || !asked.contains_key(&expected.to_ascii_lowercase()),
                "seed {seed}: R6 re-resolved the bound slug"
            );
        }
        if let Err(message) = result {
            assert!(!message.contains(SECRET), "seed {seed}: a URL was shown");
        }
    }
}

/// Git in `directory`, with `global` as its only user configuration and no
/// system one.
fn git_with(directory: &Path, global: &Path, arguments: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", global)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

fn git(directory: &Path, arguments: &[&str]) -> Option<String> {
    git_with(directory, &directory.join(".no-global-config"), arguments)
}

fn repository() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    std::fs::write(directory.path().join(".no-global-config"), "").unwrap();
    git(directory.path(), &["init", "-q"]);
    assert!(directory.path().join(".git").exists(), "git init failed");
    directory
}

fn configure(directory: &Path, steps: &[&[&str]]) {
    for step in steps {
        let mut arguments = vec!["config", "--add"];
        arguments.extend_from_slice(step);
        let status = Command::new("git")
            .args(&arguments)
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", directory.join(".no-global-config"))
            .status()
            .unwrap();
        assert!(status.success(), "git config failed");
    }
}

fn described(urls: &[RemoteUrl]) -> Vec<(String, Direction, String)> {
    urls.iter()
        .map(|url| (url.selector.clone(), url.direction, url.url.clone()))
        .collect()
}

/// R1's reader: every fetch and push URL (pushurl and pushInsteadOf
/// honoured) of origin and of each remote push resolution can pick, each
/// with the key that selects it. Git rewrites a remote's url with
/// pushInsteadOf but leaves an explicit pushurl as written, and the reader
/// reports what Git will use.
#[test]
fn every_remote_a_push_could_use_is_read_from_git() {
    let directory = repository();
    let path = directory.path();
    configure(
        path,
        &[
            &["remote.origin.url", "https://github.com/owner/repo.git"],
            &["remote.origin.pushurl", "git@github.com:owner/repo.git"],
            &["remote.origin.pushurl", "https://github.com/fork/repo"],
            &["url.https://github.com/.pushInsteadOf", "gh:"],
            &["remote.upstream.url", "gh:old/name"],
            &["remote.pushDefault", "upstream"],
            &["remote.mine.url", "https://github.com/owner/other"],
            &["branch.feature.pushRemote", "mine"],
            &["branch.local.remote", "."],
            &["branch.main.remote", "origin"],
        ],
    );
    let urls = publish_urls(|arguments| git(path, arguments)).unwrap();
    let entry =
        |selector: &str, direction, url: &str| (selector.to_owned(), direction, url.to_owned());
    use Direction::{Fetch, Push};
    assert_eq!(
        described(&urls),
        vec![
            entry("origin", Fetch, "https://github.com/owner/repo.git"),
            entry("origin", Push, "git@github.com:owner/repo.git"),
            entry("origin", Push, "https://github.com/fork/repo"),
            entry("remote.pushDefault", Fetch, "gh:old/name"),
            entry("remote.pushDefault", Push, "https://github.com/old/name"),
            entry(
                "branch.feature.pushremote",
                Fetch,
                "https://github.com/owner/other"
            ),
            entry(
                "branch.feature.pushremote",
                Push,
                "https://github.com/owner/other"
            ),
        ]
    );
    // origin's second push URL is a fork, so the launch is refused.
    let refused = require_bound("owner/repo", None, &urls, parse, identify).unwrap_err();
    assert!(refused.contains("fork/repo"));
}

#[test]
fn a_push_remote_git_cannot_name_or_per_worktree_config_refuses_the_launch() {
    // A selector holding a credential-bearing URL is named by its key only.
    let secret = format!("https://user:{SECRET}@git.example.net/owner/repo.git");
    for key in [
        "remote.pushDefault",
        "branch.main.pushRemote",
        "branch.main.remote",
    ] {
        let missing = repository();
        configure(
            missing.path(),
            &[
                &["remote.origin.url", "https://github.com/owner/repo.git"],
                &[key, &secret],
            ],
        );
        let refused = publish_urls(|arguments| git(missing.path(), arguments)).unwrap_err();
        assert!(
            refused.contains(&key.to_ascii_lowercase()) || refused.contains(key),
            "key named"
        );
        assert!(!refused.contains(SECRET), "a selector's value was shown");
        assert!(
            !refused.contains("git.example.net"),
            "a selector's value was shown"
        );
    }

    let worktrees = repository();
    configure(
        worktrees.path(),
        &[
            &["remote.origin.url", "https://github.com/owner/repo.git"],
            &["extensions.worktreeConfig", "true"],
        ],
    );
    let refused = publish_urls(|arguments| git(worktrees.path(), arguments)).unwrap_err();
    assert!(refused.contains("per-worktree"));

    let bare = repository();
    let refused = publish_urls(|arguments| git(bare.path(), arguments)).unwrap_err();
    assert!(refused.contains("no origin remote"));

    // Only origin: its fetch and push URL, the same one.
    let plain = repository();
    configure(
        plain.path(),
        &[&["remote.origin.url", "https://github.com/old/name"]],
    );
    let urls = publish_urls(|arguments| git(plain.path(), arguments)).unwrap();
    assert_eq!(urls.len(), 2);
    // A renamed repository's clone with the old URL is the same repository.
    assert_eq!(
        require_bound("owner/repo", None, &urls, parse, identify),
        Ok(1)
    );
}

/// R5 over the files Git reads for `path`.
fn unconditional(path: &Path, global: &Path) -> Result<(), String> {
    let files = config_files(path, |arguments| git_with(path, global, arguments));
    require_unconditional(&files, Some(path))
}

const ONBRANCH: &str = "[includeIf \"onbranch:fix/*\"]\n\tpath = branch-push.config\n";
const PUSH_ELSEWHERE: &str =
    "[remote \"origin\"]\n\tpushurl = https://user:ghp_fixture_secret@git.example.net/x.git\n";

/// R5 with real repositories: a branch-conditional include in local config,
/// in a file local config includes, in global config, or a push setting
/// behind a gitdir include refuses the checkout, naming the file only.
#[test]
fn a_branch_conditional_include_anywhere_git_reads_refuses_the_checkout() {
    // Local config.
    let local = repository();
    let path = local.path();
    configure(
        path,
        &[&["remote.origin.url", "https://github.com/owner/repo.git"]],
    );
    std::fs::write(path.join(".git").join("branch-push.config"), PUSH_ELSEWHERE).unwrap();
    let config = path.join(".git").join("config");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(ONBRANCH);
    std::fs::write(&config, text).unwrap();
    let global = path.join(".no-global-config");
    let refused = unconditional(path, &global).unwrap_err();
    assert!(refused.contains("branch-conditional"), "local onbranch");
    assert!(
        refused.contains(&config.display().to_string()),
        "names the file"
    );
    assert!(
        !refused.contains("fix/*") && !refused.contains(SECRET),
        "shows contents"
    );
    // Git itself does not show the inactive include's push URL here.
    assert_eq!(
        git(path, &["remote", "get-url", "--push", "origin"]).as_deref(),
        Some("https://github.com/owner/repo.git")
    );

    // An included file, itself included through a relative path.
    let included = repository();
    let path = included.path();
    let extra = path.join("shared.config");
    std::fs::write(&extra, format!("[user]\n\tname = fixture\n{ONBRANCH}")).unwrap();
    configure(path, &[&["include.path", "../shared.config"]]);
    let refused = unconditional(path, &path.join(".no-global-config")).unwrap_err();
    assert!(
        refused.contains(&extra.display().to_string()),
        "names the included file"
    );

    // Global config, and a file it includes through `~/`.
    let home = repository();
    let path = home.path();
    let global = path.join("global.config");
    std::fs::write(path.join("deep.config"), ONBRANCH).unwrap();
    std::fs::write(&global, "[include]\n\tpath = ~/deep.config\n").unwrap();
    let refused = unconditional(path, &global).unwrap_err();
    assert!(refused.contains("deep.config"), "global include");

    // A push setting behind a gitdir include, which differs in a worktree.
    let located = repository();
    let path = located.path();
    std::fs::write(path.join("work.config"), PUSH_ELSEWHERE).unwrap();
    configure(
        path,
        &[&["includeIf.gitdir:/never/.path", "../work.config"]],
    );
    let refused = unconditional(path, &path.join(".no-global-config")).unwrap_err();
    assert!(
        refused.contains("location-conditional"),
        "gitdir push setting"
    );
    assert!(!refused.contains(SECRET), "shows contents");

    // An identity behind a gitdir include, a cycle and a missing include pass.
    let fine = repository();
    let path = fine.path();
    std::fs::write(
        path.join("id.config"),
        "[user]\n\temail = a@example.com\n[include]\n\tpath = id.config\n",
    )
    .unwrap();
    configure(
        path,
        &[
            &["includeIf.gitdir:/never/.path", "../id.config"],
            &["include.path", "../missing.config"],
            &["remote.origin.url", "https://github.com/owner/repo.git"],
        ],
    );
    assert_eq!(unconditional(path, &path.join(".no-global-config")), Ok(()));
}

/// One include line of a generated configuration file.
#[derive(Clone, Copy)]
enum Link {
    Plain(usize),
    OnBranch(usize),
    GitDir(usize),
    HasConfig(usize),
}

/// Seeded graphs of configuration files (includes of every kind, cycles,
/// missing targets, and push or harmless sections): R5 refuses exactly when
/// a file reachable from the roots holds an onbranch include, or a file
/// reachable through a gitdir include holds remote, url, branch or push
/// settings, and its message names a file, never a value.
#[test]
fn r5_matches_its_oracle_over_seeded_include_graphs() {
    // Each (file, condition) is scanned once, so no chain passes Git's
    // include depth with five files.
    const FILES: usize = 5;
    let mut outcomes = BTreeSet::new();
    for seed in 1..=64u64 {
        let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
        let directory = tempfile::tempdir().unwrap();
        let file = |index: usize| directory.path().join(format!("c{index}.config"));
        let mut links: Vec<Vec<Link>> = Vec::new();
        let mut pushes = Vec::new();
        let mut exists = Vec::new();
        for index in 0..FILES {
            let mut text = String::from("[core]\n\tbare = false\n");
            let push = rng.next().is_multiple_of(3);
            if push {
                text.push_str(&format!(
                    "[{}]\n\tpushurl = https://{SECRET}@git.example.net/x\n",
                    rng.pick(&[
                        "remote \"origin\"",
                        "url \"https://x/\"",
                        "branch \"fix\"",
                        "push"
                    ])
                ));
            }
            let mut own = Vec::new();
            for _ in 0..(rng.next() % 3) {
                let target = (rng.next() % (FILES as u64 + 1)) as usize;
                let link = *rng.pick(&[
                    Link::Plain(target),
                    Link::Plain(target),
                    Link::OnBranch(target),
                    Link::GitDir(target),
                    Link::HasConfig(target),
                ]);
                let (header, target) = match link {
                    Link::Plain(target) => ("[include]".to_owned(), target),
                    Link::OnBranch(target) => ("[includeIf \"onbranch:fix/*\"]".to_owned(), target),
                    Link::GitDir(target) => ("[includeIf \"gitdir:/never/\"]".to_owned(), target),
                    Link::HasConfig(target) => (
                        "[includeIf \"hasconfig:remote.*.url:https://x/**\"]".to_owned(),
                        target,
                    ),
                };
                // Target FILES is a file that never exists.
                text.push_str(&format!("{header}\n\tpath = c{target}.config\n"));
                own.push(link);
            }
            // Some files are never written: Git skips a missing include.
            let written = index == 0 || !rng.next().is_multiple_of(5);
            if written {
                std::fs::write(file(index), text).unwrap();
            }
            exists.push(written);
            pushes.push(push);
            links.push(own);
        }
        // The oracle walks the same graph by index.
        let mut refused = false;
        let mut seen = BTreeSet::new();
        let mut stack = vec![(0usize, false)];
        while let Some((index, located)) = stack.pop() {
            if index >= FILES || !exists[index] || !seen.insert((index, located)) {
                continue;
            }
            if located && pushes[index] {
                refused = true;
            }
            for link in &links[index] {
                match *link {
                    Link::OnBranch(_) => refused = true,
                    Link::Plain(target) | Link::HasConfig(target) => stack.push((target, located)),
                    Link::GitDir(target) => stack.push((target, true)),
                }
            }
        }
        let result = require_unconditional(&[file(0)], None);
        assert_eq!(result.is_err(), refused, "seed {seed}: R5 oracle disagrees");
        outcomes.insert(refused);
        if let Err(message) = result {
            assert!(!message.contains(SECRET), "seed {seed}: a value was shown");
            assert!(
                !message.contains("fix/*"),
                "seed {seed}: a condition was shown"
            );
            assert!(message.contains(".config"), "seed {seed}: no file named");
        }
    }
    assert_eq!(
        outcomes.len(),
        2,
        "the seeds cover refused and allowed graphs"
    );
}

/// R5 reads every place Git reads: the global file `git var` names is among
/// the files, and so are the repository's own and its worktree file.
#[test]
fn the_files_r5_reads_include_global_local_and_worktree_config() {
    let checkout = repository();
    let path = checkout.path();
    let global = path.join("global.config");
    std::fs::write(&global, "[user]\n\tname = fixture\n").unwrap();
    let files: Vec<PathBuf> = config_files(path, |arguments| git_with(path, &global, arguments));
    let has = |wanted: &Path| {
        files
            .iter()
            .any(|file| file.canonicalize().ok() == wanted.canonicalize().ok() || file == wanted)
    };
    assert!(has(&global), "global config");
    assert!(has(&path.join(".git").join("config")), "local config");
    assert!(
        files.iter().any(|file| file.ends_with("config.worktree")),
        "worktree config"
    );
}

/// R4 and R6: the binding and its id are recorded with the launch, which
/// Retry starts again; a launch recorded before ids has none.
#[test]
fn the_binding_survives_the_recorded_launch() {
    let launch = Launch {
        github_repository: Some("owner/repo".into()),
        github_repository_id: Some(1),
        ..Launch::default()
    };
    let recorded: Launch = serde_json::from_str(&serde_json::to_string(&launch).unwrap()).unwrap();
    assert_eq!(recorded.github_repository.as_deref(), Some("owner/repo"));
    assert_eq!(recorded.github_repository_id, Some(1));
    let mut older = serde_json::to_value(&launch).unwrap();
    assert!(
        older
            .as_object_mut()
            .unwrap()
            .remove("githubRepositoryId")
            .is_some()
    );
    let older: Launch = serde_json::from_value(older).unwrap();
    assert_eq!(
        older.github_repository_id, None,
        "an older record resolves once"
    );
    let typed: Launch =
        serde_json::from_str(&serde_json::to_string(&Launch::default()).unwrap()).unwrap();
    assert_eq!(
        typed.github_repository, None,
        "a typed launch stays unbound"
    );
}
