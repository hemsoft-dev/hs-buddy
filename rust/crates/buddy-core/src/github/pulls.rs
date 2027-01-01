use std::collections::{BTreeMap, HashSet};

use futures::stream::{self, StreamExt};
use jiff::{ToSpan, civil::Date};
use serde_json::{Value, json};

use super::{
    AccountScope, ApiRequest, GitHubClient, GitHubClients, GitHubError, GitHubLabel, PrMode,
    PullRef, RepositoryRef,
};

const MAX_SEARCH_PAGES: usize = 50;
const ACCOUNT_FETCH_CONCURRENCY: usize = 3;
pub(crate) const PULL_LIST_FRAGMENT: &str = r#"
fragment NativePullList on PullRequest {
   number title state createdAt updatedAt mergedAt headRefName baseRefName headRefOid
   changedFiles isDraft reviewDecision author {login avatarUrl(size: 64)} repository {nameWithOwner databaseId}
   assignees {totalCount}
   labels(first:20) {nodes {name color}}
   latestOpinion:reviews(last:1,author:$reviewer) {nodes {state}}
   recentReviews:reviews(last:100) {nodes {state author {login}} pageInfo {hasPreviousPage}}
   reviewThreads(first:100) {totalCount nodes {isResolved} pageInfo {hasNextPage}}
}
"#;
pub(crate) const PULL_FRAGMENT: &str = r#"
fragment NativePullSummary on PullRequest {
 ...NativePullList body
 assigneeList:assignees(first:20) {nodes {login}}
 reviewRequests(first:20) {nodes {requestedReviewer {__typename ... on User {login} ... on Team {name slug}}}}
 commits {totalCount}
 comments {totalCount}
 closingIssuesReferences(first:5) {nodes {number title url state repository {nameWithOwner}}}
}
"#;
const SEARCH_QUERY: &str = r#"
query NativePullRequests($query:String!,$reviewer:String!,$after:String) {
 search(query:$query,type:ISSUE,first:20,after:$after) {
  issueCount pageInfo {hasNextPage endCursor}
  nodes { ...NativePullList }
 }
}
"#;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LinkedIssue {
    pub repository: RepositoryRef,
    pub number: u64,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    pub url: String,
    /// True when confirmed by GitHub `closingIssuesReferences`; false when inferred from branch name.
    #[serde(default)]
    pub confirmed: bool,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct PullSummary {
    pub target: PullRef,
    /// Original-case `owner/repo` from GitHub `repository.nameWithOwner` when returned.
    #[serde(default)]
    pub repo_full_name: Option<String>,
    /// GitHub's immutable numeric repository ID (`repository.databaseId`), when returned.
    pub repository_id: Option<u64>,
    pub title: String,
    pub author: String,
    #[serde(
        default,
        deserialize_with = "super::browsing::deserialize_optional_web_url"
    )]
    pub author_avatar_url: Option<String>,
    /// List queries omit the description; Some("") is a loaded empty body.
    /// Never serialized to the disk data cache.
    #[serde(skip)]
    pub body: Option<String>,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    pub merged_at: Option<String>,
    pub head_branch: String,
    pub base_branch: String,
    pub head_sha: String,
    pub draft: bool,
    pub i_approved: bool,
    /// None means historical reviews exceed the fully retrieved window.
    pub approval_count: Option<usize>,
    /// Assignee count used as Electron's `approvals / assignees` denominator (`?` when 0).
    #[serde(default)]
    pub assignee_count: Option<u64>,
    #[serde(default)]
    pub labels: Vec<GitHubLabel>,
    pub review_decision: Option<String>,
    pub thread_count: u64,
    /// Complete resolved review thread count; `None` when thread list was paginated/omitted.
    #[serde(default)]
    pub threads_resolved: Option<u64>,
    /// Complete unresolved review thread count; `None` when thread list was paginated/omitted.
    #[serde(default)]
    pub threads_unresolved: Option<u64>,
    pub changed_files: u64,
    /// Assigned logins loaded on PR detail (`assigneeList`).
    #[serde(default)]
    pub assignees: Vec<String>,
    /// Requested user or team reviewers loaded on PR detail (`reviewRequests`).
    #[serde(default)]
    pub requested_reviewers: Vec<String>,
    /// Latest review state per reviewer login from `recentReviews` (for detail history summary).
    #[serde(default)]
    pub latest_reviews: Vec<(String, String)>,
    /// Total commit count loaded on PR detail.
    #[serde(default)]
    pub commit_count: Option<u64>,
    /// Total PR comment count loaded on PR detail.
    #[serde(default)]
    pub comment_count: Option<u64>,
    /// Confirmed closing issues loaded on PR detail (`closingIssuesReferences`).
    #[serde(default)]
    pub closing_issues: Vec<LinkedIssue>,
}

impl PullSummary {
    pub fn matches_filter(&self, text: &str) -> bool {
        let text = text.trim().to_lowercase();
        text.is_empty()
            || [
                &self.title,
                &self.author,
                &self.head_branch,
                &self.base_branch,
                &self.target.repository.full_name(),
                &format!("#{}", self.target.number),
            ]
            .iter()
            .any(|value| value.to_lowercase().contains(&text))
    }

    /// Return the primary linked issue: prefers the first GitHub-confirmed
    /// `closingIssuesReferences` entry, falling back to Electron's `issue-<N>`
    /// branch name convention (marked `confirmed: false`).
    pub fn linked_issue(&self) -> Option<LinkedIssue> {
        if let Some(first) = self.closing_issues.first() {
            return Some(first.clone());
        }
        let number = parse_branch_issue_number(&self.head_branch)?;
        Some(LinkedIssue {
            repository: self.target.repository.clone(),
            number,
            title: None,
            state: None,
            url: format!("{}/issues/{number}", self.target.repository.web_url()),
            confirmed: false,
        })
    }

    pub(crate) fn from_graphql(value: &Value) -> Result<Self, GitHubError> {
        let raw_full_name = text(&value["repository"], "nameWithOwner")?;
        let repository = RepositoryRef::parse(raw_full_name)?;
        let repository_id = value["repository"]["databaseId"]
            .as_u64()
            .filter(|&id| id > 0);
        let target = PullRef::new(
            repository,
            value["number"].as_u64().ok_or(GitHubError::InvalidData)?,
        )?;
        let opinions = value["latestOpinion"]["nodes"]
            .as_array()
            .ok_or(GitHubError::InvalidData)?;
        let i_approved = opinions.last().is_some_and(|v| v["state"] == "APPROVED");
        let recent = parse_recent_reviews(value.get("recentReviews"))?;
        let approval_count = recent.approval_count;
        let latest_reviews = recent.latest_reviews;
        let assignee_count = value
            .get("assignees")
            .and_then(|v| v.get("totalCount"))
            .and_then(Value::as_u64);
        let labels = parse_graphql_labels(value.get("labels"))?;
        let thread_count = value["reviewThreads"]["totalCount"]
            .as_u64()
            .ok_or(GitHubError::InvalidData)?;
        let (threads_resolved, threads_unresolved) =
            parse_thread_counts(value.get("reviewThreads"))?;
        let assignees = parse_assignee_logins(value.get("assigneeList"));
        let requested_reviewers = parse_requested_reviewers(value.get("reviewRequests"));
        let commit_count = value
            .get("commits")
            .and_then(|v| v.get("totalCount"))
            .and_then(Value::as_u64);
        let comment_count = value
            .get("comments")
            .and_then(|v| v.get("totalCount"))
            .and_then(Value::as_u64);
        let closing_issues = parse_closing_issues(value.get("closingIssuesReferences"));
        Ok(Self {
            target,
            repo_full_name: Some(raw_full_name.to_string()),
            repository_id,
            title: text(value, "title")?.into(),
            author: value["author"]["login"]
                .as_str()
                .unwrap_or("Deleted account")
                .into(),
            author_avatar_url: super::details::web_url(&value["author"]["avatarUrl"]),
            body: value
                .get("body")
                .map(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .ok_or(GitHubError::InvalidData)
                })
                .transpose()?,
            state: text(value, "state")?.into(),
            created_at: text(value, "createdAt")?.into(),
            updated_at: text(value, "updatedAt")?.into(),
            merged_at: value["mergedAt"].as_str().map(Into::into),
            head_branch: text(value, "headRefName")?.into(),
            base_branch: text(value, "baseRefName")?.into(),
            head_sha: text(value, "headRefOid")?.into(),
            draft: value["isDraft"].as_bool().ok_or(GitHubError::InvalidData)?,
            i_approved,
            approval_count,
            assignee_count,
            labels,
            review_decision: value["reviewDecision"].as_str().map(Into::into),
            thread_count,
            threads_resolved,
            threads_unresolved,
            changed_files: value["changedFiles"]
                .as_u64()
                .ok_or(GitHubError::InvalidData)?,
            assignees,
            requested_reviewers,
            latest_reviews,
            commit_count,
            comment_count,
            closing_issues,
        })
    }
}

fn parse_graphql_labels(connection: Option<&Value>) -> Result<Vec<GitHubLabel>, GitHubError> {
    let Some(connection) = connection else {
        return Ok(Vec::new());
    };
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut labels = Vec::with_capacity(nodes.len());
    for node in nodes {
        if node.is_null() {
            continue;
        }
        let name = text(node, "name")?;
        labels.push(GitHubLabel::new(name, node["color"].as_str()));
    }
    Ok(labels)
}

fn parse_thread_counts(
    connection: Option<&Value>,
) -> Result<(Option<u64>, Option<u64>), GitHubError> {
    let Some(connection) = connection else {
        return Ok((None, None));
    };
    let Some(nodes) = connection.get("nodes").and_then(Value::as_array) else {
        return Ok((None, None));
    };
    let has_next = connection
        .get("pageInfo")
        .and_then(|pi| pi.get("hasNextPage"))
        .and_then(Value::as_bool);
    // Only report exact resolved/unresolved counts when the entire thread
    // connection fit in the single bounded page.
    if has_next != Some(false) {
        return Ok((None, None));
    }
    let mut resolved = 0u64;
    let mut unresolved = 0u64;
    for node in nodes {
        if node.is_null() {
            continue;
        }
        match node.get("isResolved").and_then(Value::as_bool) {
            Some(true) => resolved += 1,
            Some(false) => unresolved += 1,
            None => return Err(GitHubError::InvalidData),
        }
    }
    Ok((Some(resolved), Some(unresolved)))
}

fn parse_branch_issue_number(branch: &str) -> Option<u64> {
    let lower = branch.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let needle = b"issue-";
    let mut offset = 0;
    while offset + needle.len() < bytes.len() {
        let Some(pos) = lower[offset..].find("issue-") else {
            break;
        };
        let start = offset + pos;
        let boundary_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let digits_start = start + needle.len();
        if boundary_ok {
            let digits_end = bytes[digits_start..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count()
                + digits_start;
            if digits_end > digits_start {
                let end_ok =
                    digits_end == bytes.len() || !bytes[digits_end].is_ascii_alphanumeric();
                if end_ok
                    && let Ok(num) = lower[digits_start..digits_end].parse::<u64>()
                    && num > 0
                    && num <= i32::MAX as u64
                {
                    return Some(num);
                }
            }
        }
        offset = digits_start;
    }
    None
}

fn parse_assignee_logins(connection: Option<&Value>) -> Vec<String> {
    let Some(nodes) = connection
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut logins = Vec::new();
    for node in nodes {
        if let Some(login) = node.get("login").and_then(Value::as_str)
            && !login.is_empty()
            && seen.insert(login.to_ascii_lowercase())
        {
            logins.push(login.to_string());
        }
    }
    logins
}

fn parse_requested_reviewers(connection: Option<&Value>) -> Vec<String> {
    let Some(nodes) = connection
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut reviewers = Vec::new();
    for node in nodes {
        let Some(reviewer) = node.get("requestedReviewer") else {
            continue;
        };
        let label = reviewer
            .get("login")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                reviewer
                    .get("slug")
                    .and_then(Value::as_str)
                    .or_else(|| reviewer.get("name").and_then(Value::as_str))
                    .map(|team| format!("team:{team}"))
            });
        if let Some(label) = label
            && !label.is_empty()
            && seen.insert(label.to_ascii_lowercase())
        {
            reviewers.push(label);
        }
    }
    reviewers
}

fn parse_closing_issues(connection: Option<&Value>) -> Vec<LinkedIssue> {
    let Some(nodes) = connection
        .and_then(|c| c.get("nodes"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut issues = Vec::new();
    for node in nodes {
        if node.is_null() {
            continue;
        }
        let Some(number) = node
            .get("number")
            .and_then(Value::as_u64)
            .filter(|&n| n > 0 && n <= i32::MAX as u64)
        else {
            continue;
        };
        let Some(repo) = node
            .get("repository")
            .and_then(|r| r.get("nameWithOwner"))
            .and_then(Value::as_str)
            .and_then(|full| RepositoryRef::parse(full).ok())
        else {
            continue;
        };
        let url = node
            .get("url")
            .and_then(Value::as_str)
            .filter(|raw| super::details::is_safe_web_url(raw))
            .map(str::to_string)
            .unwrap_or_else(|| format!("{}/issues/{number}", repo.web_url()));
        issues.push(LinkedIssue {
            repository: repo,
            number,
            title: node.get("title").and_then(Value::as_str).map(Into::into),
            state: node.get("state").and_then(Value::as_str).map(Into::into),
            url,
            confirmed: true,
        });
    }
    issues
}

struct RecentReviewsSummary {
    approval_count: Option<usize>,
    latest_reviews: Vec<(String, String)>,
}

fn parse_recent_reviews(connection: Option<&Value>) -> Result<RecentReviewsSummary, GitHubError> {
    let Some(connection) = connection else {
        return Ok(RecentReviewsSummary {
            approval_count: None,
            latest_reviews: Vec::new(),
        });
    };
    let reviews = connection["nodes"]
        .as_array()
        .ok_or(GitHubError::InvalidData)?;
    let previous = connection["pageInfo"]["hasPreviousPage"]
        .as_bool()
        .ok_or(GitHubError::InvalidData)?;
    let mut latest: BTreeMap<String, (String, String)> = BTreeMap::new();
    for review in reviews {
        if let Some(author) = review["author"]["login"].as_str() {
            let state = text(review, "state")?.to_string();
            latest.insert(author.to_ascii_lowercase(), (author.to_string(), state));
        }
    }
    let latest_reviews = latest.into_values().collect::<Vec<_>>();
    let approval_count = if previous {
        None
    } else {
        Some(
            latest_reviews
                .iter()
                .filter(|(_, state)| state == "APPROVED")
                .count(),
        )
    };
    Ok(RecentReviewsSummary {
        approval_count,
        latest_reviews,
    })
}

pub(crate) fn text<'a>(value: &'a Value, key: &str) -> Result<&'a str, GitHubError> {
    value
        .get(key)
        .and_then(Value::as_str)
        .ok_or(GitHubError::InvalidData)
}

#[derive(Debug)]
pub struct PullSearchResult {
    pub items: Vec<PullSummary>,
    pub truncated: bool,
    /// A successful source must never hide a failed source in multi-query modes.
    pub warnings: Vec<GitHubError>,
}

/// A pull request summary paired with the configured account that read it.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AccountPull {
    pub account: AccountScope,
    pub pull: PullSummary,
}

/// Combined pull request list across all configured GitHub accounts.
#[derive(Debug)]
pub struct MultiAccountPullResult {
    pub items: Vec<AccountPull>,
    pub truncated: bool,
    /// Per-account non-fatal warnings when at least one account succeeded.
    pub warnings: Vec<String>,
    /// Accounts whose credentials or access failed during this read.
    pub revoked_accounts: Vec<AccountScope>,
}

/// Failure from [`GitHubClients::pull_requests_all`] carrying the exact subset
/// of accounts whose credentials or access were revoked, so callers never evict
/// caches belonging to accounts that merely timed out or hit a network error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiAccountPullError {
    pub error: GitHubError,
    pub revoked_accounts: Vec<AccountScope>,
}

fn is_access_revoked(error: &GitHubError) -> bool {
    matches!(
        error,
        GitHubError::Authentication
            | GitHubError::Denied
            | GitHubError::CliUnavailable
            | GitHubError::NotFound
    )
}

impl GitHubClients {
    /// Fetch a PR list mode across all configured accounts in parallel (bounded),
    /// retaining each winning row's source account and deduplicating by PR URL
    /// in configured account order.
    pub async fn pull_requests_all(
        &self,
        accounts: &[AccountScope],
        mode: PrMode,
        merged_days: u32,
        force: bool,
    ) -> Result<MultiAccountPullResult, MultiAccountPullError> {
        self.pull_requests_all_at(
            accounts,
            mode,
            merged_days,
            jiff::tz::Offset::UTC
                .to_datetime(jiff::Timestamp::now())
                .date(),
            force,
        )
        .await
    }

    pub async fn pull_requests_all_at(
        &self,
        accounts: &[AccountScope],
        mode: PrMode,
        merged_days: u32,
        today: Date,
        force: bool,
    ) -> Result<MultiAccountPullResult, MultiAccountPullError> {
        let mut seen_accounts = HashSet::new();
        let ordered: Vec<AccountScope> = accounts
            .iter()
            .filter(|account| seen_accounts.insert(account.key()))
            .cloned()
            .collect();
        if ordered.is_empty() {
            return Err(MultiAccountPullError {
                error: GitHubError::InvalidAccount,
                revoked_accounts: Vec::new(),
            });
        }
        let account_count = ordered.len();
        let outcomes: Vec<(AccountScope, Result<PullSearchResult, GitHubError>)> =
            stream::iter(ordered.into_iter().map(|account| {
                let clients = self.clone();
                let client = self.for_account(account.clone());
                async move {
                    let result = client
                        .pull_requests_at(mode, merged_days, today, force)
                        .await;
                    if let Err(GitHubError::NotFound) = result {
                        // `cache.rs` already records and evicts Authentication,
                        // Denied, and CliUnavailable once; NotFound is only an
                        // account-level revocation for namespace PR searches.
                        clients.record_account_revocation(&account, false);
                        client.invalidate();
                    }
                    (account, result)
                }
            }))
            .buffered(ACCOUNT_FETCH_CONCURRENCY)
            .collect()
            .await;

        let mut revoked_logins: BTreeMap<String, GitHubError> = BTreeMap::new();
        for (account, outcome) in &outcomes {
            let login_error = match outcome {
                Err(error)
                    if matches!(
                        error,
                        GitHubError::Authentication | GitHubError::CliUnavailable
                    ) =>
                {
                    Some(error.clone())
                }
                Ok(result) => result
                    .warnings
                    .iter()
                    .find(|warning| {
                        matches!(
                            warning,
                            GitHubError::Authentication | GitHubError::CliUnavailable
                        )
                    })
                    .cloned(),
                _ => None,
            };
            if let Some(error) = login_error {
                revoked_logins
                    .entry(account.username().to_ascii_lowercase())
                    .or_insert(error);
            }
        }

        let mut successful_accounts = 0usize;
        let mut auth_errors = 0usize;
        let mut first_error: Option<GitHubError> = None;
        let mut first_revoked_error: Option<GitHubError> = None;
        let mut truncated = false;
        let mut warnings = Vec::new();
        let mut revoked_accounts = Vec::new();
        let mut seen_urls = HashSet::new();
        let mut items = Vec::new();

        for (account, outcome) in outcomes {
            match outcome {
                Ok(result) => {
                    let sibling_login_error = revoked_logins
                        .get(&account.username().to_ascii_lowercase())
                        .cloned();
                    let warning_revoked = result
                        .warnings
                        .iter()
                        .find(|warning| is_access_revoked(warning))
                        .cloned();
                    if let Some(revoked) = sibling_login_error.or(warning_revoked) {
                        if matches!(revoked, GitHubError::Authentication) {
                            auth_errors += 1;
                        }
                        self.for_account(account.clone()).invalidate_memory();
                        revoked_accounts.push(account.clone());
                        if first_revoked_error.is_none() {
                            first_revoked_error = Some(revoked.clone());
                        }
                        if first_error.is_none() {
                            first_error = Some(revoked.clone());
                        }
                        warnings.push(format!(
                            "{}/{}: {revoked}",
                            account.organization(),
                            account.username()
                        ));
                        continue;
                    }
                    successful_accounts += 1;
                    truncated |= result.truncated;
                    for warning in result.warnings {
                        if account_count > 1 {
                            warnings.push(format!(
                                "{}/{}: {warning}",
                                account.organization(),
                                account.username()
                            ));
                        } else {
                            warnings.push(warning.to_string());
                        }
                    }
                    for pull in result.items {
                        if seen_urls.insert(pull.target.web_url()) {
                            items.push(AccountPull {
                                account: account.clone(),
                                pull,
                            });
                        }
                    }
                }
                Err(error) => {
                    let effective_revoked = if is_access_revoked(&error) {
                        Some(error.clone())
                    } else {
                        revoked_logins
                            .get(&account.username().to_ascii_lowercase())
                            .cloned()
                    };
                    if matches!(error, GitHubError::Authentication)
                        || matches!(effective_revoked, Some(GitHubError::Authentication))
                    {
                        auth_errors += 1;
                    }
                    if let Some(revoked) = effective_revoked {
                        self.for_account(account.clone()).invalidate_memory();
                        revoked_accounts.push(account.clone());
                        if first_revoked_error.is_none() {
                            first_revoked_error = Some(revoked);
                        }
                    }
                    if first_error.is_none() {
                        first_error = Some(error.clone());
                    }
                    warnings.push(format!(
                        "{}/{}: {error}",
                        account.organization(),
                        account.username()
                    ));
                }
            }
        }

        if successful_accounts == 0 {
            let error = if let Some(revoked) = first_revoked_error {
                revoked
            } else if auth_errors == account_count {
                GitHubError::Authentication
            } else {
                first_error.unwrap_or(GitHubError::InvalidData)
            };
            return Err(MultiAccountPullError {
                error,
                revoked_accounts,
            });
        }

        items.sort_by(|left, right| {
            sort_date(&right.pull, mode)
                .cmp(sort_date(&left.pull, mode))
                .then_with(|| left.pull.target.cmp(&right.pull.target))
        });

        Ok(MultiAccountPullResult {
            items,
            truncated,
            warnings,
            revoked_accounts,
        })
    }
}

impl GitHubClient {
    pub async fn pull_requests(
        &self,
        mode: PrMode,
        merged_days: u32,
        force: bool,
    ) -> Result<PullSearchResult, GitHubError> {
        self.pull_requests_at(
            mode,
            merged_days,
            jiff::tz::Offset::UTC
                .to_datetime(jiff::Timestamp::now())
                .date(),
            force,
        )
        .await
    }

    pub async fn pull_requests_at(
        &self,
        mode: PrMode,
        merged_days: u32,
        today: Date,
        force: bool,
    ) -> Result<PullSearchResult, GitHubError> {
        let merged_after = today
            .checked_sub(i64::from(merged_days.clamp(1, 3650)).days())
            .map_err(|_| GitHubError::InvalidData)?
            .to_string();
        let mut result = PullSearchResult {
            items: Vec::new(),
            truncated: false,
            warnings: Vec::new(),
        };
        let mut unique = BTreeMap::new();
        let mut successful_sources = 0;
        let personal = self.namespace_is_personal(force).await?;
        for query in mode.searches_in_namespace(&self.account, &merged_after, personal) {
            match self
                .search_pulls(&format!("{query} sort:updated-desc"), force)
                .await
            {
                Ok((pulls, truncated)) => {
                    successful_sources += 1;
                    result.truncated |= truncated;
                    for pull in pulls {
                        // A later source can contain the newer review state.
                        unique.insert(pull.target.clone(), pull);
                    }
                }
                Err(error) => {
                    if is_access_revoked(&error) {
                        return Err(error);
                    }
                    let limited = matches!(error, GitHubError::RateLimited { .. });
                    result.warnings.push(error);
                    if limited {
                        break;
                    }
                }
            }
        }
        if successful_sources == 0 {
            return Err(result
                .warnings
                .first()
                .cloned()
                .unwrap_or(GitHubError::InvalidData));
        }
        if mode == PrMode::MyPrs && unique.is_empty() {
            let (pulls, truncated) = self.viewer_pulls(force).await?;
            result.truncated |= truncated;
            for pull in pulls {
                unique.insert(pull.target.clone(), pull);
            }
        }
        result.items = unique
            .into_values()
            .filter(|pull| mode.includes_review(pull.i_approved))
            .collect();
        result.items.sort_by(|left, right| {
            sort_date(right, mode)
                .cmp(sort_date(left, mode))
                .then_with(|| left.target.cmp(&right.target))
        });
        Ok(result)
    }

    pub async fn namespace_is_personal(&self, force: bool) -> Result<bool, GitHubError> {
        let response = self
            .request(
                ApiRequest::get(format!("/users/{}", self.account.organization())),
                force,
            )
            .await?;
        match response.value.body["type"].as_str() {
            Some("User") => Ok(true),
            Some("Organization") => Ok(false),
            _ => Err(GitHubError::InvalidData),
        }
    }

    async fn viewer_pulls(&self, force: bool) -> Result<(Vec<PullSummary>, bool), GitHubError> {
        let query = format!(
            "query NativeViewerPulls($reviewer:String!,$after:String) {{viewer {{login pullRequests(states:[OPEN],first:20,after:$after,orderBy:{{field:UPDATED_AT,direction:DESC}}) {{pageInfo {{hasNextPage endCursor}} nodes {{...NativePullList}}}}}}}}\n{PULL_LIST_FRAGMENT}"
        );
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        for _ in 0..MAX_SEARCH_PAGES {
            let loaded = self
                .request(
                    ApiRequest::graphql(
                        &query,
                        json!({"reviewer":self.account.username(),"after":cursor}),
                        false,
                    ),
                    force,
                )
                .await?;
            let viewer = &loaded.value.body["data"]["viewer"];
            if !text(viewer, "login")?.eq_ignore_ascii_case(self.account.username()) {
                return Err(GitHubError::Authentication);
            }
            let connection = &viewer["pullRequests"];
            for node in connection["nodes"]
                .as_array()
                .ok_or(GitHubError::InvalidData)?
            {
                let pull = PullSummary::from_graphql(node)?;
                if pull
                    .target
                    .repository
                    .owner()
                    .eq_ignore_ascii_case(self.account.organization())
                {
                    if !pull.author.eq_ignore_ascii_case(self.account.username())
                        || pull.state != "OPEN"
                    {
                        return Err(GitHubError::InvalidData);
                    }
                    items.push(pull);
                }
            }
            if !connection["pageInfo"]["hasNextPage"]
                .as_bool()
                .ok_or(GitHubError::InvalidData)?
            {
                return Ok((items, false));
            }
            let next = connection["pageInfo"]["endCursor"]
                .as_str()
                .filter(|value| {
                    !value.is_empty() && value.len() <= 1024 && !value.chars().any(char::is_control)
                })
                .ok_or(GitHubError::InvalidData)?;
            if !seen.insert(next.to_string()) {
                return Err(GitHubError::InvalidData);
            }
            cursor = Some(next.into());
        }
        Ok((items, true))
    }

    pub(crate) async fn search_pulls(
        &self,
        query: &str,
        force: bool,
    ) -> Result<(Vec<PullSummary>, bool), GitHubError> {
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        let mut items = Vec::new();
        let mut truncated = false;
        for page in 0..MAX_SEARCH_PAGES {
            let response = self
                .request(
                    ApiRequest::graphql(
                        &format!("{SEARCH_QUERY}\n{PULL_LIST_FRAGMENT}"),
                        json!({"query":query,"reviewer":self.account.username(),"after":cursor}),
                        false,
                    ),
                    force,
                )
                .await?;
            let search = &response.value.body["data"]["search"];
            let total = search["issueCount"]
                .as_u64()
                .ok_or(GitHubError::InvalidData)?;
            truncated |= total > 1000;
            let nodes = search["nodes"].as_array().ok_or(GitHubError::InvalidData)?;
            for node in nodes {
                items.push(PullSummary::from_graphql(node)?);
            }
            let more = search["pageInfo"]["hasNextPage"]
                .as_bool()
                .ok_or(GitHubError::InvalidData)?;
            if !more {
                return Ok((items, truncated));
            }
            let next = search["pageInfo"]["endCursor"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 1024 && !s.chars().any(char::is_control))
                .ok_or(GitHubError::InvalidData)?;
            if !seen.insert(next.to_string()) {
                return Err(GitHubError::InvalidData);
            }
            cursor = Some(next.into());
            if page + 1 == MAX_SEARCH_PAGES {
                truncated = true;
            }
        }
        Ok((items, truncated))
    }
}

fn sort_date(pull: &PullSummary, mode: PrMode) -> &str {
    if mode == PrMode::RecentlyMerged {
        pull.merged_at.as_deref().unwrap_or(&pull.updated_at)
    } else {
        &pull.updated_at
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AccountScope, ApiResponse, GitHubClients, Transport};
    use super::*;
    use std::sync::{Arc, Mutex};

    fn node(number: u64, state: &str) -> Value {
        json!({"number":number,"repository":{"nameWithOwner":"team/repo"},"title":format!("Real fixture PR {number}"),"body":"The PR body","author":{"login":"contributor"},"state":"OPEN","createdAt":"2026-10-01T00:00:00Z","updatedAt":"2026-10-15T00:00:00Z","mergedAt":null,"headRefName":"feature/fixture","baseRefName":"main","headRefOid":"0123456789012345678901234567890123456789","changedFiles":2,"isDraft":false,"reviewDecision":"APPROVED","latestOpinion":{"nodes":[{"state":state}]},"recentReviews":{"nodes":[{"state":"APPROVED","author":{"login":"reviewer"}},{"state":"CHANGES_REQUESTED","author":{"login":"reviewer"}}],"pageInfo":{"hasPreviousPage":false}},"reviewThreads":{"totalCount":2}})
    }

    struct ParityFixture {
        fallback: bool,
        wrong_viewer: bool,
        calls: Mutex<Vec<ApiRequest>>,
    }
    impl Transport for ParityFixture {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            request: ApiRequest,
        ) -> super::super::transport::ApiFuture<'a> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(request.clone());
                let body = if request.method == reqwest::Method::GET {
                    json!({"type":"Organization"})
                } else {
                    let payload = request.body.as_ref().unwrap();
                    let query = payload["query"].as_str().unwrap();
                    if query.contains("NativeViewerPulls") {
                        let next = !payload["variables"]["after"].is_null();
                        let mut own = node(if next { 8 } else { 7 }, "COMMENTED");
                        own["author"] = json!({"login":"Second"});
                        let mut outside = own.clone();
                        outside["number"] = json!(9);
                        outside["repository"] = json!({"nameWithOwner":"another/private"});
                        json!({"data":{"viewer":{"login":if self.wrong_viewer {"Other"} else {"Second"},"pullRequests":{"nodes":if next {vec![own]} else {vec![own,outside]},"pageInfo":{"hasNextPage":!next,"endCursor":if next {Value::Null} else {json!("viewer-two")}}}}}})
                    } else {
                        let mut older = node(7, "COMMENTED");
                        older["state"] = json!("MERGED");
                        older["mergedAt"] = json!("2026-10-14T12:00:00Z");
                        older["updatedAt"] = json!("2026-10-15T23:00:00Z");
                        let mut newer = node(8, "COMMENTED");
                        newer["state"] = json!("MERGED");
                        newer["mergedAt"] = json!("2026-10-15T12:00:00Z");
                        newer["updatedAt"] = json!("2026-10-15T12:00:00Z");
                        json!({"data":{"search":{"issueCount":if self.fallback {0} else {2},"nodes":if self.fallback {vec![]} else {vec![older,newer]},"pageInfo":{"hasNextPage":false,"endCursor":null}}}})
                    }
                };
                Ok(ApiResponse {
                    status: 200,
                    headers: Default::default(),
                    body,
                })
            })
        }
    }
    #[tokio::test]
    async fn empty_my_prs_search_falls_back_to_paginated_viewer_prs_without_other_namespaces() {
        let transport = Arc::new(ParityFixture {
            fallback: true,
            wrong_viewer: false,
            calls: Mutex::new(Vec::new()),
        });
        let client = GitHubClients::with_transport(transport.clone())
            .for_account(AccountScope::new("Second", "team").unwrap());
        let result = client.pull_requests(PrMode::MyPrs, 7, true).await.unwrap();
        assert_eq!(
            result
                .items
                .iter()
                .map(|pull| pull.target.number)
                .collect::<Vec<_>>(),
            [7, 8]
        );
        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(
            calls[3].body.as_ref().unwrap()["variables"]["after"],
            "viewer-two"
        );
    }
    #[tokio::test]
    async fn viewer_fallback_rejects_a_credential_for_a_different_login() {
        let client = GitHubClients::with_transport(Arc::new(ParityFixture {
            fallback: true,
            wrong_viewer: true,
            calls: Mutex::new(Vec::new()),
        }))
        .for_account(AccountScope::new("Second", "team").unwrap());
        assert!(matches!(
            client.pull_requests(PrMode::MyPrs, 7, true).await,
            Err(GitHubError::Authentication)
        ));
    }
    #[tokio::test]
    async fn recently_merged_order_uses_merge_time_instead_of_later_comment_updates() {
        let client = GitHubClients::with_transport(Arc::new(ParityFixture {
            fallback: false,
            wrong_viewer: false,
            calls: Mutex::new(Vec::new()),
        }))
        .for_account(AccountScope::new("Second", "team").unwrap());
        let result = client
            .pull_requests(PrMode::RecentlyMerged, 7, true)
            .await
            .unwrap();
        assert_eq!(
            result
                .items
                .iter()
                .map(|pull| pull.target.number)
                .collect::<Vec<_>>(),
            [8, 7]
        );
    }

    struct SearchFixture {
        calls: Mutex<Vec<ApiRequest>>,
        repeat_cursor: bool,
        personal: bool,
    }

    #[test]
    fn lightweight_lists_do_not_invent_review_counts_or_loaded_descriptions() {
        let mut value = node(7, "APPROVED");
        value.as_object_mut().unwrap().remove("body");
        value.as_object_mut().unwrap().remove("recentReviews");
        let summary = PullSummary::from_graphql(&value).unwrap();
        assert!(summary.i_approved);
        assert_eq!(summary.approval_count, None);
        assert_eq!(summary.body, None);
        let metadata = PullSummary::from_graphql(&node(7, "APPROVED")).unwrap();
        assert_eq!(
            metadata.approval_count,
            Some(0),
            "a later changes-requested review replaces the old approval"
        );
        assert_eq!(metadata.body.as_deref(), Some("The PR body"));
    }

    #[test]
    fn list_fragment_selects_rich_metadata_and_truncated_threads_stay_unknown() {
        assert!(PULL_LIST_FRAGMENT.contains("assignees {totalCount}"));
        assert!(PULL_LIST_FRAGMENT.contains("labels(first:20)"));
        assert!(PULL_LIST_FRAGMENT.contains("recentReviews:reviews(last:100)"));
        assert!(PULL_LIST_FRAGMENT.contains("reviewThreads(first:100)"));
        assert!(!PULL_LIST_FRAGMENT.contains("body"));

        let mut complete = node(7, "APPROVED");
        complete["assignees"] = json!({"totalCount": 3});
        complete["labels"] = json!({"nodes": [{"name": "bug", "color": "d73a4a"}, {"name": "bad", "color": "nope"}]});
        complete["reviewThreads"] = json!({
            "totalCount": 2,
            "nodes": [{"isResolved": true}, {"isResolved": false}],
            "pageInfo": {"hasNextPage": false}
        });
        let summary = PullSummary::from_graphql(&complete).unwrap();
        assert_eq!(summary.assignee_count, Some(3));
        assert_eq!(summary.labels.len(), 2);
        assert_eq!(summary.labels[0].color.as_deref(), Some("d73a4a"));
        assert_eq!(summary.labels[1].color, None);
        assert_eq!(summary.threads_resolved, Some(1));
        assert_eq!(summary.threads_unresolved, Some(1));

        let mut truncated = complete.clone();
        truncated["reviewThreads"]["pageInfo"]["hasNextPage"] = json!(true);
        let summary = PullSummary::from_graphql(&truncated).unwrap();
        assert_eq!(summary.threads_resolved, None);
        assert_eq!(summary.threads_unresolved, None);
    }

    impl Transport for SearchFixture {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            request: ApiRequest,
        ) -> super::super::transport::ApiFuture<'a> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(request.clone());
                if request.method == reqwest::Method::GET {
                    return Ok(ApiResponse {
                        status: 200,
                        headers: Default::default(),
                        body: json!({"type":if self.personal {"User"}else{"Organization"}}),
                    });
                }
                let variables = &request.body.as_ref().unwrap()["variables"];
                let next = !variables["after"].is_null();
                let body = json!({"data":{"search":{"issueCount":2,"nodes":if next {vec![node(7,"APPROVED"),node(8,"COMMENTED")]}else{vec![node(7,"APPROVED")]},"pageInfo":{"hasNextPage":!next||self.repeat_cursor,"endCursor":"page-2"}}}});
                Ok(ApiResponse {
                    status: 200,
                    headers: Default::default(),
                    body,
                })
            })
        }
    }

    #[tokio::test]
    async fn modes_page_merge_and_classify_actual_latest_review_without_duplicate_cards() {
        let transport = Arc::new(SearchFixture {
            calls: Mutex::new(Vec::new()),
            repeat_cursor: false,
            personal: false,
        });
        let client = GitHubClients::with_transport(transport.clone())
            .for_account(AccountScope::new("HemSoft", "team").unwrap());
        let needs = client
            .pull_requests(PrMode::NeedsReview, 7, true)
            .await
            .unwrap();
        assert_eq!(needs.items.len(), 1);
        assert_eq!(needs.items[0].target.number, 8);
        assert_eq!(needs.items[0].approval_count, Some(0));
        assert_eq!(
            transport.calls.lock().unwrap().len(),
            7,
            "namespace lookup plus all three incumbent searches with both pages"
        );
        let nudge = client
            .pull_requests(PrMode::NeedANudge, 7, true)
            .await
            .unwrap();
        assert_eq!(
            nudge
                .items
                .iter()
                .map(|p| p.target.number)
                .collect::<Vec<_>>(),
            [7]
        );
        assert!(nudge.items[0].matches_filter("feature/fixture"));
        assert!(!nudge.items[0].matches_filter("unrelated"));
        assert!(
            transport
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == reqwest::Method::POST)
                .all(|r| r.body.as_ref().unwrap()["variables"]["reviewer"] == "HemSoft")
        );
    }

    #[tokio::test]
    async fn repeated_pagination_cursor_is_a_visible_failure_not_an_infinite_loop() {
        let transport = Arc::new(SearchFixture {
            calls: Mutex::new(Vec::new()),
            repeat_cursor: true,
            personal: false,
        });
        let client = GitHubClients::with_transport(transport.clone())
            .for_account(AccountScope::new("first", "team").unwrap());
        assert!(matches!(
            client.pull_requests(PrMode::MyPrs, 7, false).await,
            Err(GitHubError::InvalidData)
        ));
        assert_eq!(transport.calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn personal_namespaces_use_user_scope_instead_of_an_organization_search() {
        let transport = Arc::new(SearchFixture {
            calls: Mutex::new(Vec::new()),
            repeat_cursor: false,
            personal: true,
        });
        let client = GitHubClients::with_transport(transport.clone())
            .for_account(AccountScope::new("First", "Personal").unwrap());
        client.pull_requests(PrMode::MyPrs, 7, true).await.unwrap();
        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls[0].path, "/users/Personal");
        let query = calls[1].body.as_ref().unwrap()["variables"]["query"]
            .as_str()
            .unwrap();
        assert!(query.contains("user:Personal"));
        assert!(!query.contains("org:Personal"));
    }

    struct MultiAccountFixture {
        /// Optional delay in milliseconds per username so responses can arrive out of order.
        delays_ms: BTreeMap<String, u64>,
        /// Optional error returned for a username.
        errors: BTreeMap<String, GitHubError>,
        /// GraphQL nodes returned per username.
        nodes: BTreeMap<String, Vec<Value>>,
    }

    impl Transport for MultiAccountFixture {
        fn request<'a>(
            &'a self,
            account: &'a AccountScope,
            request: ApiRequest,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
        > {
            Box::pin(async move {
                if let Some(&ms) = self.delays_ms.get(account.username()) {
                    tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                }
                if let Some(error) = self.errors.get(account.username()) {
                    return Err(error.clone());
                }
                if request.path.starts_with("/users/") {
                    return Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: json!({"type": "Organization"}),
                    });
                }
                let nodes = self
                    .nodes
                    .get(account.username())
                    .cloned()
                    .unwrap_or_default();
                Ok(ApiResponse {
                    status: 200,
                    headers: BTreeMap::new(),
                    body: json!({
                        "data": {
                            "search": {
                                "issueCount": nodes.len(),
                                "pageInfo": {"hasNextPage": false, "endCursor": null},
                                "nodes": nodes
                            }
                        }
                    }),
                })
            })
        }
    }

    fn pr_node(
        repo: &str,
        number: u64,
        title: &str,
        updated: &str,
        merged: Option<&str>,
        approved: bool,
    ) -> Value {
        json!({
            "number": number,
            "title": title,
            "state": if merged.is_some() { "MERGED" } else { "OPEN" },
            "createdAt": "2026-10-01T00:00:00Z",
            "updatedAt": updated,
            "mergedAt": merged,
            "headRefName": "feat",
            "baseRefName": "main",
            "headRefOid": format!("{number:040x}"),
            "changedFiles": 1,
            "isDraft": false,
            "reviewDecision": if approved { "APPROVED" } else { "REVIEW_REQUIRED" },
            "author": {"login": "alice"},
            "repository": {"nameWithOwner": repo, "databaseId": 42},
            "latestOpinion": {"nodes": if approved { vec![json!({"state": "APPROVED"})] } else { vec![] }},
            "reviewThreads": {"totalCount": 1}
        })
    }

    #[tokio::test]
    async fn multi_account_aggregation_preserves_configured_order_and_source_viewer_state() {
        // Account 1 responds slower than Account 2, yet Account 1 must win the
        // duplicate PR #7 and retain its own unapproved state without merging.
        let mut delays_ms = BTreeMap::new();
        delays_ms.insert("first".into(), 30);
        delays_ms.insert("second".into(), 1);
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "first".into(),
            vec![
                pr_node(
                    "team/shared",
                    7,
                    "Shared PR",
                    "2026-10-10T10:00:00Z",
                    None,
                    false,
                ),
                pr_node(
                    "team/alpha",
                    1,
                    "First only",
                    "2026-10-08T10:00:00Z",
                    None,
                    false,
                ),
            ],
        );
        nodes.insert(
            "second".into(),
            vec![
                pr_node(
                    "team/shared",
                    7,
                    "Shared PR",
                    "2026-10-10T10:00:00Z",
                    None,
                    true,
                ),
                pr_node(
                    "team/beta",
                    2,
                    "Second only",
                    "2026-10-12T10:00:00Z",
                    None,
                    false,
                ),
            ],
        );
        let clients = GitHubClients::with_transport(Arc::new(MultiAccountFixture {
            delays_ms,
            errors: BTreeMap::new(),
            nodes,
        }));
        let first = AccountScope::new("first", "team").unwrap();
        let second = AccountScope::new("second", "team").unwrap();
        let merged = clients
            .pull_requests_all_at(
                &[first.clone(), second.clone(), first.clone()],
                PrMode::MyPrs,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap();
        assert!(merged.warnings.is_empty());
        assert!(merged.revoked_accounts.is_empty());
        // Sorted by updated_at desc: #2 (10-12, second), #7 (10-10, first), #1 (10-08, first).
        assert_eq!(merged.items.len(), 3);
        assert_eq!(merged.items[0].pull.target.number, 2);
        assert_eq!(merged.items[0].account, second);
        assert_eq!(merged.items[1].pull.target.number, 7);
        assert_eq!(merged.items[1].account, first);
        assert!(
            !merged.items[1].pull.i_approved,
            "winning row must retain first account's unapproved state, never merging second's approval"
        );
        assert_eq!(merged.items[2].pull.target.number, 1);
        assert_eq!(merged.items[2].account, first);
    }

    #[tokio::test]
    async fn multi_account_partial_auth_failure_warns_and_all_auth_failure_errors() {
        let first = AccountScope::new("first", "team").unwrap();
        let second = AccountScope::new("second", "team").unwrap();

        let mut errors = BTreeMap::new();
        errors.insert("first".into(), GitHubError::Authentication);
        let mut nodes = BTreeMap::new();
        nodes.insert(
            "second".into(),
            vec![pr_node(
                "team/beta",
                9,
                "Second merged",
                "2026-10-10T10:00:00Z",
                Some("2026-10-14T12:00:00Z"),
                false,
            )],
        );
        let partial_clients = GitHubClients::with_transport(Arc::new(MultiAccountFixture {
            delays_ms: BTreeMap::new(),
            errors,
            nodes,
        }));
        let partial = partial_clients
            .pull_requests_all_at(
                &[first.clone(), second.clone()],
                PrMode::RecentlyMerged,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap();
        assert_eq!(partial.items.len(), 1);
        assert_eq!(partial.items[0].account, second);
        assert_eq!(partial.revoked_accounts, vec![first.clone()]);
        assert_eq!(partial.warnings.len(), 1);

        let mut all_errors = BTreeMap::new();
        all_errors.insert("first".into(), GitHubError::Authentication);
        all_errors.insert("second".into(), GitHubError::Authentication);
        let failing_clients = GitHubClients::with_transport(Arc::new(MultiAccountFixture {
            delays_ms: BTreeMap::new(),
            errors: all_errors,
            nodes: BTreeMap::new(),
        }));
        let err = failing_clients
            .pull_requests_all_at(
                &[first.clone(), second.clone()],
                PrMode::MyPrs,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(err.error, GitHubError::Authentication);
        assert_eq!(err.revoked_accounts, vec![first.clone(), second.clone()]);

        // Mixed total failure (Account 1 times out, Account 2 loses auth): must
        // return the access-revoked error with ONLY Account 2 in revoked_accounts
        // so Account 1's unrelated caches stay intact during an outage.
        let mut mixed_errors = BTreeMap::new();
        mixed_errors.insert("first".into(), GitHubError::Timeout);
        mixed_errors.insert("second".into(), GitHubError::Authentication);
        let mixed_clients = GitHubClients::with_transport(Arc::new(MultiAccountFixture {
            delays_ms: BTreeMap::new(),
            errors: mixed_errors,
            nodes: BTreeMap::new(),
        }));
        let mixed_err = mixed_clients
            .pull_requests_all_at(
                &[first.clone(), second.clone()],
                PrMode::MyPrs,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(mixed_err.error, GitHubError::Authentication);
        assert_eq!(mixed_err.revoked_accounts, vec![second.clone()]);

        // Partial source behavior inside a multi-query mode (NeedsReview):
        // - A non-rate-limit GraphQL error (mapped to Denied by checked()) on one
        //   search source preserves valid rows from the other sources and warns.
        // - A genuine credential revocation (Authentication) discards partial rows
        //   and marks the account revoked.
        struct PartialSourceFixture {
            first_error: GitHubError,
        }
        impl Transport for PartialSourceFixture {
            fn request<'a>(
                &'a self,
                account: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
            > {
                Box::pin(async move {
                    if request.path.starts_with("/users/") {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: json!({"type": "Organization"}),
                        });
                    }
                    let q = request
                        .body
                        .as_ref()
                        .and_then(|b| b["variables"]["query"].as_str())
                        .unwrap_or("");
                    if account.username() == "first" && q.contains("reviewed-by:") {
                        return Err(self.first_error.clone());
                    }
                    let number = if account.username() == "first" {
                        11
                    } else {
                        22
                    };
                    Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: json!({
                            "data": {
                                "search": {
                                    "issueCount": 1,
                                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                                    "nodes": [pr_node(
                                        "team/repo",
                                        number,
                                        "Needs review PR",
                                        "2026-10-14T00:00:00Z",
                                        None,
                                        false
                                    )]
                                }
                            }
                        }),
                    })
                })
            }
        }
        let partial_non_permission =
            GitHubClients::with_transport(Arc::new(PartialSourceFixture {
                first_error: GitHubError::InvalidData,
            }))
            .pull_requests_all_at(
                &[first.clone(), second.clone()],
                PrMode::NeedsReview,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap();
        assert!(partial_non_permission.revoked_accounts.is_empty());
        assert_eq!(partial_non_permission.items.len(), 2);
        assert_eq!(partial_non_permission.warnings.len(), 1);

        for revoked_error in [
            GitHubError::Denied,
            GitHubError::Authentication,
            GitHubError::NotFound,
        ] {
            let partial_revoked = GitHubClients::with_transport(Arc::new(PartialSourceFixture {
                first_error: revoked_error,
            }))
            .pull_requests_all_at(
                &[first.clone(), second.clone()],
                PrMode::NeedsReview,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap();
            assert_eq!(partial_revoked.revoked_accounts, vec![first.clone()]);
            assert_eq!(partial_revoked.items.len(), 1);
            assert_eq!(partial_revoked.items[0].account, second);
            assert_eq!(partial_revoked.items[0].pull.target.number, 22);
        }
    }

    #[tokio::test]
    async fn same_login_auth_failure_drops_cached_sibling_organization_rows() {
        struct SiblingOrgAuthFixture {
            fail_org_b: std::sync::atomic::AtomicBool,
        }
        impl Transport for SiblingOrgAuthFixture {
            fn request<'a>(
                &'a self,
                account: &'a AccountScope,
                request: ApiRequest,
            ) -> super::super::transport::ApiFuture<'a> {
                Box::pin(async move {
                    if account.organization() == "org-b"
                        && self.fail_org_b.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        return Err(GitHubError::Authentication);
                    }
                    if request.path.starts_with("/users/") {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: json!({"type": "Organization"}),
                        });
                    }
                    let repo = format!("{}/repo", account.organization());
                    let number = if account.organization() == "org-a" {
                        1
                    } else {
                        2
                    };
                    Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: json!({
                            "data": {
                                "search": {
                                    "issueCount": 1,
                                    "pageInfo": {"hasNextPage": false, "endCursor": null},
                                    "nodes": [pr_node(
                                        &repo,
                                        number,
                                        "Private PR",
                                        "2026-10-14T00:00:00Z",
                                        None,
                                        false
                                    )]
                                }
                            }
                        }),
                    })
                })
            }
        }

        let org_a = AccountScope::new("alice", "org-a").unwrap();
        let org_b = AccountScope::new("alice", "org-b").unwrap();
        let transport = Arc::new(SiblingOrgAuthFixture {
            fail_org_b: std::sync::atomic::AtomicBool::new(false),
        });
        let clients = GitHubClients::with_transport(transport.clone());

        // Prime org-a's 60s in-memory response cache while org-b has not been fetched yet.
        let initial = clients
            .for_account(org_a.clone())
            .pull_requests_at(PrMode::MyPrs, 7, Date::constant(2026, 10, 15), false)
            .await
            .unwrap();
        assert_eq!(initial.items.len(), 1);

        // Now alice's shared gh login loses authentication; org-a hits cache, org-b fails 401.
        transport
            .fail_org_b
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let err = clients
            .pull_requests_all_at(
                &[org_a.clone(), org_b.clone()],
                PrMode::MyPrs,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(err.error, GitHubError::Authentication);
        assert_eq!(err.revoked_accounts, vec![org_a.clone(), org_b.clone()]);
        assert!(clients.cache_contents().is_empty());

        // Also confirm a sibling scope that timed out is included in revoked_accounts
        // when the shared login hits Authentication on another organization.
        struct SiblingTimeoutAndAuthFixture;
        impl Transport for SiblingTimeoutAndAuthFixture {
            fn request<'a>(
                &'a self,
                account: &'a AccountScope,
                _request: ApiRequest,
            ) -> super::super::transport::ApiFuture<'a> {
                Box::pin(async move {
                    if account.organization() == "org-a" {
                        Err(GitHubError::Timeout)
                    } else {
                        Err(GitHubError::Authentication)
                    }
                })
            }
        }
        let err = GitHubClients::with_transport(Arc::new(SiblingTimeoutAndAuthFixture))
            .pull_requests_all_at(
                &[org_a.clone(), org_b.clone()],
                PrMode::MyPrs,
                7,
                Date::constant(2026, 10, 15),
                false,
            )
            .await
            .unwrap_err();
        assert_eq!(err.error, GitHubError::Authentication);
        assert_eq!(err.revoked_accounts, vec![org_a, org_b]);
    }

    #[test]
    fn detail_fields_parse_confirmed_and_inferred_linked_issues_and_reviewers() {
        let confirmed_node = json!({
            "number": 42,
            "title": "PR detail metadata",
            "state": "OPEN",
            "body": "Body markdown",
            "createdAt": "2026-10-10T10:00:00Z",
            "updatedAt": "2026-10-15T12:00:00Z",
            "mergedAt": null,
            "headRefName": "fix/issue-99",
            "baseRefName": "main",
            "headRefOid": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "changedFiles": 3,
            "isDraft": false,
            "reviewDecision": "REVIEW_REQUIRED",
            "author": {"login": "alice"},
            "repository": {"nameWithOwner": "TeamOrg/DemoRepo", "databaseId": 7},
            "assignees": {"totalCount": 2},
            "assigneeList": {"nodes": [{"login": "bob"}, {"login": "carol"}]},
            "reviewRequests": {"nodes": [
                {"requestedReviewer": {"__typename": "User", "login": "dave"}},
                {"requestedReviewer": {"__typename": "Team", "name": "Core", "slug": "core-team"}}
            ]},
            "commits": {"totalCount": 5},
            "comments": {"totalCount": 4},
            "closingIssuesReferences": {"nodes": [{
                "number": 123,
                "title": "Fix layout",
                "url": "https://github.com/TeamOrg/DemoRepo/issues/123",
                "state": "OPEN",
                "repository": {"nameWithOwner": "TeamOrg/DemoRepo"}
            }]},
            "labels": {"nodes": []},
            "latestOpinion": {"nodes": [{"state": "APPROVED"}]},
            "recentReviews": {"nodes": [
                {"state": "COMMENTED", "author": {"login": "bob"}},
                {"state": "APPROVED", "author": {"login": "bob"}}
            ], "pageInfo": {"hasPreviousPage": false}},
            "reviewThreads": {"totalCount": 1, "nodes": [{"isResolved": false}], "pageInfo": {"hasNextPage": false}}
        });
        let summary = PullSummary::from_graphql(&confirmed_node).unwrap();
        assert_eq!(summary.assignees, vec!["bob", "carol"]);
        assert_eq!(summary.requested_reviewers, vec!["dave", "team:core-team"]);
        assert_eq!(summary.commit_count, Some(5));
        assert_eq!(summary.comment_count, Some(4));
        assert_eq!(
            summary.latest_reviews,
            vec![("bob".to_string(), "APPROVED".to_string())]
        );
        let linked = summary.linked_issue().unwrap();
        assert_eq!(linked.number, 123);
        assert!(linked.confirmed);
        assert_eq!(linked.title.as_deref(), Some("Fix layout"));

        // Without closingIssuesReferences, fall back to branch issue-<N> as inferred.
        let mut inferred_node = confirmed_node.clone();
        inferred_node["closingIssuesReferences"] = json!({"nodes": []});
        let inferred = PullSummary::from_graphql(&inferred_node)
            .unwrap()
            .linked_issue()
            .unwrap();
        assert_eq!(inferred.number, 99);
        assert!(!inferred.confirmed);
        assert_eq!(inferred.repository, summary.target.repository);
    }
}
