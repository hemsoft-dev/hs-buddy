//! R1 to R4 of `buddy_core::ralph::binding`, with the Git reader run against
//! real repositories and GitHub's identity lookup injected. Kept in the app's
//! test binary so they run where the core library's tests cannot.
use buddy_core::ralph::binding::{Direction, RemoteUrl, publish_urls, require_bound};
use buddy_core::ralph::launch::Launch;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

/// A token-bearing URL never appears in a message.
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

fn url(remote: &str, direction: Direction, slug: &str) -> RemoteUrl {
    RemoteUrl {
        remote: remote.into(),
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
        remote: "origin".into(),
        direction: Push,
        url: "/srv/mirror.git".into(),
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
            "push default",
            with(
                origin("owner/repo", "owner/repo"),
                url("upstream", Push, "fork/repo"),
            ),
            Some("remote 'upstream' is fork/repo"),
        ),
        (
            "push default renamed",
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
        let result = require_bound("owner/repo", &urls, parse, identify);
        match refusal {
            None => assert_eq!(result, Ok(()), "case {case}: should hold"),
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
        &origin("gone/repo", "gone/repo"),
        parse,
        identify,
    )
    .unwrap_err();
    assert!(message.contains("could not confirm gone/repo"));
    assert!(message.contains("HTTP 404"));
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

/// Seeded sets of remotes and URLs: the check holds exactly when origin has
/// both a fetch and a push URL, every URL names a GitHub repository, and
/// every slug, the handoff's included, resolves to the handoff's id. GitHub
/// is asked at most once per slug, and no message shows a URL.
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
    for seed in 1..=64u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let expected = *rng.pick(&["owner/repo", "old/name", "gone/repo"]);
        let count = (rng.next() % 6) as usize;
        let urls: Vec<RemoteUrl> = (0..count)
            .map(|_| {
                let remote = *rng.pick(REMOTES);
                let direction = if remote == "origin" && rng.next().is_multiple_of(2) {
                    Direction::Fetch
                } else {
                    Direction::Push
                };
                if rng.next().is_multiple_of(9) {
                    RemoteUrl {
                        remote: remote.into(),
                        direction,
                        url: format!("https://{SECRET}@gitlab.example/owner/repo"),
                    }
                } else {
                    url(remote, direction, rng.pick(SLUGS))
                }
            })
            .collect();
        let mut asked = BTreeMap::<String, u32>::new();
        let result = require_bound(expected, &urls, parse, |slug| {
            *asked.entry(slug.to_ascii_lowercase()).or_default() += 1;
            identify(slug)
        });
        let has = |direction| {
            urls.iter()
                .any(|url| url.remote == "origin" && url.direction == direction)
        };
        let holds = has(Direction::Fetch)
            && has(Direction::Push)
            && identify(expected).is_ok()
            && urls.iter().all(|url| {
                parse(&url.url).is_some_and(|slug| identify(&slug).ok() == identify(expected).ok())
            });
        assert_eq!(result.is_ok(), holds, "seed {seed}: R1-R3 oracle disagrees");
        assert!(
            asked.values().all(|&count| count == 1),
            "seed {seed}: a slug was resolved twice"
        );
        if let Err(message) = result {
            assert!(!message.contains(SECRET), "seed {seed}: a URL was shown");
        }
    }
}

/// Git in `directory` with no user or system configuration.
fn git(directory: &Path, arguments: &[&str]) -> Option<String> {
    let empty = directory.join(".no-global-config");
    std::fs::write(&empty, "").ok()?;
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", &empty)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    (output.status.success() && !text.is_empty()).then_some(text)
}

fn repository() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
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
        .map(|url| (url.remote.clone(), url.direction, url.url.clone()))
        .collect()
}

/// R1's reader: origin's fetch URLs and every push URL (pushurl and
/// pushInsteadOf honoured), plus each remote push resolution can pick. Git
/// rewrites a remote's url with pushInsteadOf but leaves an explicit pushurl
/// as written, and the reader reports what Git will push to.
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
    let fetch = |remote: &str, url: &str| (remote.to_owned(), Direction::Fetch, url.to_owned());
    let push = |remote: &str, url: &str| (remote.to_owned(), Direction::Push, url.to_owned());
    assert_eq!(
        described(&urls),
        vec![
            fetch("origin", "https://github.com/owner/repo.git"),
            push("origin", "git@github.com:owner/repo.git"),
            push("origin", "https://github.com/fork/repo"),
            push("upstream", "https://github.com/old/name"),
            push("mine", "https://github.com/owner/other"),
        ]
    );
    // origin's second push URL is a fork, so the launch is refused.
    let refused = require_bound("owner/repo", &urls, parse, identify).unwrap_err();
    assert!(refused.contains("fork/repo"));
}

#[test]
fn a_push_remote_git_cannot_name_or_per_worktree_config_refuses_the_launch() {
    let missing = repository();
    configure(
        missing.path(),
        &[
            &["remote.origin.url", "https://github.com/owner/repo.git"],
            &["remote.pushDefault", "elsewhere"],
        ],
    );
    let refused = publish_urls(|arguments| git(missing.path(), arguments)).unwrap_err();
    assert!(refused.contains("remote 'elsewhere'"));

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
    assert_eq!(require_bound("owner/repo", &urls, parse, identify), Ok(()));
}

/// R4: the binding is recorded with the launch, which Retry starts again.
#[test]
fn the_binding_survives_the_recorded_launch() {
    let launch = Launch {
        github_repository: Some("owner/repo".into()),
        ..Launch::default()
    };
    let recorded: Launch = serde_json::from_str(&serde_json::to_string(&launch).unwrap()).unwrap();
    assert_eq!(recorded.github_repository.as_deref(), Some("owner/repo"));
    let typed: Launch =
        serde_json::from_str(&serde_json::to_string(&Launch::default()).unwrap()).unwrap();
    assert_eq!(
        typed.github_repository, None,
        "a typed launch stays unbound"
    );
}
