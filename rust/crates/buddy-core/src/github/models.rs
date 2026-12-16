use serde::{Deserialize, Serialize};

use super::GitHubError;
use crate::config::GitHubAccount;

/// Both organization and username participate in routing and cache identity.
#[derive(Debug, Clone, Serialize)]
pub struct AccountScope {
    username: String,
    organization: String,
}

impl<'de> Deserialize<'de> for AccountScope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            username: String,
            organization: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        Self::new(&raw.username, &raw.organization).map_err(serde::de::Error::custom)
    }
}

impl AccountScope {
    pub fn new(username: &str, organization: &str) -> Result<Self, GitHubError> {
        if !crate::gh::is_valid_slug(username) || !crate::gh::is_valid_slug(organization) {
            return Err(GitHubError::InvalidAccount);
        }
        Ok(Self {
            // Saved CLI/keyring usernames retain their configured spelling.
            // Only cache/comparison keys are case-insensitive.
            username: username.to_string(),
            organization: organization.to_string(),
        })
    }

    pub fn from_account(account: &GitHubAccount) -> Result<Self, GitHubError> {
        Self::new(&account.username, &account.org)
    }

    pub fn username(&self) -> &str {
        &self.username
    }

    pub fn organization(&self) -> &str {
        &self.organization
    }

    pub fn key(&self) -> String {
        format!("{}/{}", self.organization, self.username).to_ascii_lowercase()
    }
}

impl PartialEq for AccountScope {
    fn eq(&self, other: &Self) -> bool {
        self.username.eq_ignore_ascii_case(&other.username)
            && self.organization.eq_ignore_ascii_case(&other.organization)
    }
}

impl Eq for AccountScope {}

impl std::hash::Hash for AccountScope {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.key(), state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct RepositoryRef {
    owner: String,
    name: String,
}

impl<'de> Deserialize<'de> for RepositoryRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            owner: String,
            name: String,
        }
        let raw = Raw::deserialize(deserializer)?;
        Self::new(&raw.owner, &raw.name).map_err(serde::de::Error::custom)
    }
}

impl RepositoryRef {
    pub fn new(owner: &str, name: &str) -> Result<Self, GitHubError> {
        if !crate::gh::is_valid_slug(owner)
            || name.is_empty()
            || name.len() > 100
            || matches!(name, "." | "..")
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        {
            return Err(GitHubError::InvalidResource);
        }
        Ok(Self {
            owner: owner.to_ascii_lowercase(),
            name: name.to_ascii_lowercase(),
        })
    }

    pub fn parse(full_name: &str) -> Result<Self, GitHubError> {
        let (owner, name) = full_name
            .split_once('/')
            .ok_or(GitHubError::InvalidResource)?;
        Self::new(owner, name)
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// Validated exact-case GitHub repository bookmark fields matching Electron's
/// `repoBookmarks:create` payload (`{ folder, owner, repo, url, description }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookmarkTarget {
    pub folder: String,
    pub owner: String,
    pub repo: String,
    pub url: String,
}

impl BookmarkTarget {
    /// Build a validated bookmark payload for `target`, preserving exact casing
    /// from `display_full_name` (only when it parses back to `target`) and
    /// `account_org` (only when it matches `target.owner()` case-insensitively).
    pub fn from_validated(
        target: &RepositoryRef,
        display_full_name: Option<&str>,
        account_org: Option<&str>,
    ) -> Self {
        let (raw_owner, raw_repo) = display_full_name
            .and_then(|full| {
                let parsed = RepositoryRef::parse(full).ok()?;
                if parsed == *target {
                    full.split_once('/')
                } else {
                    None
                }
            })
            .unwrap_or((target.owner(), target.name()));
        let owner = account_org
            .filter(|org| crate::gh::is_valid_slug(org) && org.eq_ignore_ascii_case(target.owner()))
            .unwrap_or(raw_owner)
            .to_string();
        let repo = raw_repo.to_string();
        let url = format!("https://github.com/{owner}/{repo}");
        Self {
            folder: owner.clone(),
            owner,
            repo,
            url,
        }
    }
}

/// A GitHub issue or pull-request label with an optional validated 6-digit hex color.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitHubLabel {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
}

impl GitHubLabel {
    pub fn new(name: impl Into<String>, color: Option<&str>) -> Self {
        Self {
            name: name.into(),
            color: color.and_then(normalize_hex_color),
        }
    }
}

/// Normalize a 3- or 6-digit ASCII hex color (with optional leading `#`) to
/// 6 lowercase hex digits, rejecting any invalid or unsafe value.
pub fn normalize_hex_color(raw: &str) -> Option<String> {
    let trimmed = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if !trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    match trimmed.len() {
        6 => Some(trimmed.to_ascii_lowercase()),
        3 => {
            let mut out = String::with_capacity(6);
            for ch in trimmed.chars() {
                let lc = ch.to_ascii_lowercase();
                out.push(lc);
                out.push(lc);
            }
            Some(out)
        }
        _ => None,
    }
}

fn parse_favorite_entry(entry: &str) -> Option<(Option<&str>, &str)> {
    let trimmed = entry.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some((org, login)) = trimmed.split_once('/') {
        if login.contains('/')
            || !crate::gh::is_valid_slug(org)
            || super::browsing::valid_login(login).is_err()
        {
            return None;
        }
        Some((Some(org), login))
    } else if super::browsing::valid_login(trimmed).is_ok() {
        Some((None, trimmed))
    } else {
        None
    }
}

/// Whether `login` is favorited for `org` in `ui.favoriteUsers`, matching
/// Electron's `org/login` entries as well as legacy bare `login` entries.
pub fn is_favorite_user(entries: &[String], org: &str, login: &str) -> bool {
    entries
        .iter()
        .any(|entry| match parse_favorite_entry(entry) {
            Some((Some(entry_org), entry_login)) => {
                entry_org.eq_ignore_ascii_case(org) && entry_login.eq_ignore_ascii_case(login)
            }
            Some((None, entry_login)) => entry_login.eq_ignore_ascii_case(login),
            None => false,
        })
}

/// Toggle `login` in `ui.favoriteUsers` for `org`, writing Electron's `org/login`
/// format on add and clearing matching `org/login` + legacy bare `login` on remove
/// while preserving other organizations' entries. Returns the new favorite state.
pub fn toggle_favorite_user(entries: &mut Vec<String>, org: &str, login: &str) -> bool {
    if !crate::gh::is_valid_slug(org) || super::browsing::valid_login(login).is_err() {
        return false;
    }
    if is_favorite_user(entries, org, login) {
        entries.retain(|entry| match parse_favorite_entry(entry) {
            Some((Some(entry_org), entry_login)) => {
                !(entry_org.eq_ignore_ascii_case(org) && entry_login.eq_ignore_ascii_case(login))
            }
            Some((None, entry_login)) => !entry_login.eq_ignore_ascii_case(login),
            None => true,
        });
        false
    } else {
        entries.push(format!("{org}/{login}"));
        true
    }
}

/// Deduplicated bare GitHub logins favorited in `org` (from both `org/login`
/// entries for `org` and legacy bare `login` entries), preserving order.
pub fn favorite_logins_for_org(entries: &[String], org: &str) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut logins = Vec::new();
    for entry in entries {
        let Some((entry_org, login)) = parse_favorite_entry(entry) else {
            continue;
        };
        if entry_org.is_some_and(|item| !item.eq_ignore_ascii_case(org)) {
            continue;
        }
        if seen.insert(login.to_ascii_lowercase()) {
            logins.push(login.to_string());
        }
    }
    logins
}

impl RepositoryRef {
    pub fn full_name(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    pub fn api_path(&self) -> String {
        format!("/repos/{}/{}", self.owner, self.name)
    }

    pub fn web_url(&self) -> String {
        format!("https://github.com/{}/{}", self.owner, self.name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct PullRef {
    pub repository: RepositoryRef,
    pub number: u64,
}

impl<'de> Deserialize<'de> for PullRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Raw {
            repository: RepositoryRef,
            number: u64,
        }
        let raw = Raw::deserialize(deserializer)?;
        Self::new(raw.repository, raw.number).map_err(serde::de::Error::custom)
    }
}

impl PullRef {
    pub fn new(repository: RepositoryRef, number: u64) -> Result<Self, GitHubError> {
        if number == 0 || number > i32::MAX as u64 {
            return Err(GitHubError::InvalidResource);
        }
        Ok(Self { repository, number })
    }

    pub fn web_url(&self) -> String {
        format!("{}/pull/{}", self.repository.web_url(), self.number)
    }

    pub fn key(&self) -> String {
        format!("pull:{}#{}", self.repository.full_name(), self.number)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PrMode {
    MyPrs,
    NeedsReview,
    RecentlyMerged,
    NeedANudge,
}

impl PrMode {
    pub const ALL: [Self; 4] = [
        Self::MyPrs,
        Self::NeedsReview,
        Self::RecentlyMerged,
        Self::NeedANudge,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::MyPrs => "My PRs",
            Self::NeedsReview => "Needs Review",
            Self::RecentlyMerged => "Recently Merged",
            Self::NeedANudge => "Needs a nudge",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::MyPrs => "my-prs",
            Self::NeedsReview => "needs-review",
            Self::RecentlyMerged => "recently-merged",
            Self::NeedANudge => "need-a-nudge",
        }
    }

    /// Keep the incumbent dashboard's multiple search sources and exclusions.
    pub fn searches(self, account: &AccountScope, merged_after: &str) -> Vec<String> {
        self.searches_in_namespace(account, merged_after, false)
    }

    pub fn searches_in_namespace(
        self,
        account: &AccountScope,
        merged_after: &str,
        personal: bool,
    ) -> Vec<String> {
        let user = account.username();
        let org = account.organization();
        let queries = match self {
            Self::MyPrs => vec![format!("is:pr author:{user} is:open org:{org}")],
            Self::NeedsReview => vec![
                format!("is:pr review-requested:{user} is:open org:{org}"),
                format!("is:pr assignee:{user} is:open org:{org} -author:{user}"),
                format!("is:pr reviewed-by:{user} is:open org:{org}"),
            ],
            Self::RecentlyMerged => vec![
                format!("is:pr author:{user} is:merged merged:>={merged_after} org:{org}"),
                format!("is:pr reviewed-by:{user} is:merged merged:>={merged_after} org:{org}"),
            ],
            Self::NeedANudge => vec![format!("is:pr is:open reviewed-by:{user} org:{org}")],
        };
        if personal {
            queries
                .into_iter()
                .map(|q| q.replace(&format!("org:{org}"), &format!("user:{org}")))
                .collect()
        } else {
            queries
        }
    }

    pub fn includes_review(self, i_approved: bool) -> bool {
        match self {
            Self::NeedsReview => !i_approved,
            Self::NeedANudge => i_approved,
            _ => true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewMode {
    #[default]
    Card,
    List,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_and_repository_identity_cannot_be_paths_or_search_terms() {
        for value in ["", "a/b", "user org:other", "-user", "user--name"] {
            assert!(AccountScope::new(value, "org").is_err());
            assert!(AccountScope::new("user", value).is_err());
        }
        for value in ["", "..", ".", "a/b", "a?x=y", "a\n"] {
            assert!(RepositoryRef::new("org", value).is_err());
        }
        assert_eq!(
            AccountScope::new("First", "Team").unwrap(),
            AccountScope::new("first", "team").unwrap()
        );
        let exact = AccountScope::new("HemSoft", "HemSoft-Dev").unwrap();
        assert_eq!(exact.username(), "HemSoft");
        assert_eq!(exact.key(), "hemsoft-dev/hemsoft");
        assert_ne!(
            AccountScope::new("first", "team").unwrap(),
            AccountScope::new("second", "team").unwrap()
        );
        assert_eq!(
            RepositoryRef::parse("Org/a_repo.test-1").unwrap().web_url(),
            "https://github.com/org/a_repo.test-1"
        );
    }

    #[test]
    fn modes_keep_incumbent_search_and_approval_semantics() {
        let account = AccountScope::new("second", "team").unwrap();
        assert_eq!(
            PrMode::MyPrs.searches(&account, "2026-10-01"),
            ["is:pr author:second is:open org:team"]
        );
        assert_eq!(PrMode::NeedsReview.searches(&account, "").len(), 3);
        assert!(PrMode::NeedsReview.searches(&account, "")[1].contains("-author:second"));
        assert_eq!(
            PrMode::RecentlyMerged
                .searches(&account, "2026-10-01")
                .len(),
            2
        );
        assert!(
            PrMode::RecentlyMerged.searches(&account, "2026-10-01")[1]
                .contains("merged:>=2026-10-01")
        );
        assert!(PrMode::NeedANudge.includes_review(true));
        assert!(!PrMode::NeedANudge.includes_review(false));
        assert!(!PrMode::NeedsReview.includes_review(true));
        assert!(PrMode::NeedsReview.includes_review(false));
    }

    #[test]
    fn bookmark_target_preserves_validated_exact_case_and_rejects_mismatched_display() {
        let target = RepositoryRef::parse("HemSoft-Dev/HS-Buddy").unwrap();
        let exact = BookmarkTarget::from_validated(
            &target,
            Some("hemsoft-dev/HS-Buddy"),
            Some("HemSoft-Dev"),
        );
        assert_eq!(exact.folder, "HemSoft-Dev");
        assert_eq!(exact.owner, "HemSoft-Dev");
        assert_eq!(exact.repo, "HS-Buddy");
        assert_eq!(exact.url, "https://github.com/HemSoft-Dev/HS-Buddy");

        // Mismatched display name or wrong org must never hijack the target.
        let safe =
            BookmarkTarget::from_validated(&target, Some("evil-org/other-repo"), Some("OtherOrg"));
        assert_eq!(safe.owner, "hemsoft-dev");
        assert_eq!(safe.repo, "hs-buddy");
        assert_eq!(safe.url, "https://github.com/hemsoft-dev/hs-buddy");
    }

    #[test]
    fn favorite_users_interop_with_electron_org_login_and_legacy_bare_entries() {
        let mut entries = vec![
            "legacy-user".to_string(),
            "OtherOrg/alice".to_string(),
            "bad/extra/slash".to_string(),
        ];
        assert!(is_favorite_user(&entries, "TeamOrg", "legacy-user"));
        assert!(!is_favorite_user(&entries, "TeamOrg", "alice"));
        assert!(is_favorite_user(&entries, "OtherOrg", "alice"));

        assert!(toggle_favorite_user(&mut entries, "TeamOrg", "alice"));
        assert!(entries.contains(&"TeamOrg/alice".to_string()));
        assert_eq!(
            favorite_logins_for_org(&entries, "TeamOrg"),
            vec!["legacy-user".to_string(), "alice".to_string()]
        );

        // Removing alice in TeamOrg preserves OtherOrg/alice.
        assert!(!toggle_favorite_user(&mut entries, "TeamOrg", "alice"));
        assert!(is_favorite_user(&entries, "OtherOrg", "alice"));
        assert!(!is_favorite_user(&entries, "TeamOrg", "alice"));

        // Removing legacy-user clears the bare entry.
        assert!(!toggle_favorite_user(
            &mut entries,
            "TeamOrg",
            "legacy-user"
        ));
        assert!(!is_favorite_user(&entries, "TeamOrg", "legacy-user"));
    }

    #[test]
    fn hex_color_validation_accepts_3_and_6_hex_digits_only() {
        assert_eq!(normalize_hex_color("0e8a16").as_deref(), Some("0e8a16"));
        assert_eq!(normalize_hex_color("#ABC").as_deref(), Some("aabbcc"));
        assert_eq!(normalize_hex_color("zzzzzz"), None);
        assert_eq!(normalize_hex_color("12345"), None);
    }
}
