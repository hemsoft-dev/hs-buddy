use std::collections::BTreeMap;

use super::browsing::number;
use super::details::web_url;
use super::pulls::text;
use super::{
    ApiRequest, Commit, GitHubClient, GitHubError, RepositoryRef, RepositorySummary, UserSummary,
};

#[derive(Debug, Clone)]
pub struct Contributor {
    pub user: UserSummary,
    pub contributions: u64,
}

#[derive(Debug, Clone)]
pub struct WorkflowSummary {
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
    pub branch: Option<String>,
    pub created_at: String,
    pub url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct RepositoryDetail {
    pub repository: RepositorySummary,
    pub open_issues: Option<u64>,
    pub open_prs: Option<u64>,
    pub languages: BTreeMap<String, u64>,
    pub contributors: Vec<Contributor>,
    pub recent_commits: Vec<Commit>,
    pub latest_workflow: Option<WorkflowSummary>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct OrganizationOverview {
    pub repositories: Vec<RepositorySummary>,
    pub private_repositories: u64,
    pub archived_repositories: u64,
    pub stars: u64,
    pub forks: u64,
    pub open_items: u64,
    pub last_push: Option<String>,
    pub partial: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CommitActivityCoverage {
    /// Today's commit search has not loaded yet or failed (for example, rate limited).
    #[default]
    Unavailable,
    /// Every matching commit for today was aggregated into `commits_today_by_login`.
    Complete,
    /// Only a prefix of today's commits was aggregated (hit page cap, `incomplete_results`,
    /// or a later page failed).
    Partial { sampled: u64, total: u64 },
}

#[derive(Debug, Clone, Default)]
pub struct OrganizationInsights {
    pub members: Vec<UserSummary>,
    pub members_truncated: bool,
    pub open_prs_count: Option<u64>,
    pub commits_today: Option<u64>,
    /// Today's commit counts keyed by lowercased GitHub login (from `/search/commits`).
    pub commits_today_by_login: BTreeMap<String, u64>,
    /// Completeness of `commits_today_by_login` relative to all matching commits today.
    pub commits_today_coverage: CommitActivityCoverage,
    pub top_contributors: Vec<(String, u64)>,
}

const MAX_COMMIT_SEARCH_PAGES: usize = 10;

fn tally_commit_authors(items: &[serde_json::Value], by_login: &mut BTreeMap<String, u64>) {
    for item in items {
        let login = item["author"]["login"]
            .as_str()
            .or_else(|| item["committer"]["login"].as_str());
        if let Some(login) = login.filter(|s| !s.is_empty()) {
            let entry = by_login.entry(login.to_ascii_lowercase()).or_insert(0);
            *entry = entry.saturating_add(1);
        }
    }
}

impl GitHubClient {
    pub async fn repository_detail(
        &self,
        repository: &RepositoryRef,
        force: bool,
    ) -> Result<RepositoryDetail, GitHubError> {
        let summary = self.repository(repository, force).await?;
        let path = repository.api_path();
        let (counts, languages, contributors, commits, workflow) = futures::join!(
            self.repository_counts(repository, force),
            self.request(ApiRequest::get(format!("{path}/languages")), force),
            self.request(
                ApiRequest::get(format!("{path}/contributors?per_page=10")),
                force
            ),
            self.request(ApiRequest::get(format!("{path}/commits?per_page=5")), force),
            self.request(
                ApiRequest::get(format!("{path}/actions/runs?per_page=1")),
                force
            )
        );
        let mut detail = RepositoryDetail {
            repository: summary,
            open_issues: None,
            open_prs: None,
            languages: BTreeMap::new(),
            contributors: Vec::new(),
            recent_commits: Vec::new(),
            latest_workflow: None,
            warnings: Vec::new(),
        };
        match counts {
            Ok((issues, prs)) => {
                detail.open_issues = Some(issues);
                detail.open_prs = Some(prs);
            }
            Err(error) => detail.warnings.push(format!("Issue/PR counts: {error}")),
        }
        let parsed_languages = languages.and_then(|loaded| {
            loaded
                .value
                .body
                .as_object()
                .ok_or(GitHubError::InvalidData)?
                .iter()
                .map(|(name, value)| {
                    value
                        .as_u64()
                        .map(|count| (name.clone(), count))
                        .ok_or(GitHubError::InvalidData)
                })
                .collect::<Result<BTreeMap<_, _>, _>>()
        });
        match parsed_languages {
            Ok(languages) => detail.languages = languages,
            Err(error) => detail.warnings.push(format!("Languages: {error}")),
        }
        let parsed_contributors = contributors.and_then(|loaded| {
            loaded
                .value
                .body
                .as_array()
                .ok_or(GitHubError::InvalidData)?
                .iter()
                .map(|value| {
                    Ok(Contributor {
                        user: UserSummary::parse(value)?,
                        contributions: number(value, "contributions")?,
                    })
                })
                .collect::<Result<Vec<_>, GitHubError>>()
        });
        match parsed_contributors {
            Ok(contributors) => detail.contributors = contributors,
            Err(error) => detail.warnings.push(format!("Contributors: {error}")),
        }
        let parsed_commits = commits.and_then(|loaded| {
            loaded
                .value
                .body
                .as_array()
                .ok_or(GitHubError::InvalidData)?
                .iter()
                .map(|value| Commit::from_rest(repository, value))
                .collect::<Result<Vec<_>, _>>()
        });
        match parsed_commits {
            Ok(commits) => detail.recent_commits = commits,
            Err(GitHubError::EmptyRepository) => {}
            Err(error) => detail.warnings.push(format!("Recent commits: {error}")),
        }
        let parsed_workflow = workflow.and_then(|loaded| {
            let values = loaded.value.body["workflow_runs"]
                .as_array()
                .ok_or(GitHubError::InvalidData)?;
            values
                .first()
                .map(|value| {
                    Ok(WorkflowSummary {
                        name: text(value, "name")?.into(),
                        status: text(value, "status")?.into(),
                        conclusion: value["conclusion"].as_str().map(Into::into),
                        branch: value["head_branch"].as_str().map(Into::into),
                        created_at: text(value, "created_at")?.into(),
                        url: web_url(&value["html_url"]),
                    })
                })
                .transpose()
        });
        match parsed_workflow {
            Ok(workflow) => detail.latest_workflow = workflow,
            Err(error) => detail.warnings.push(format!("Latest workflow: {error}")),
        }
        Ok(detail)
    }

    pub async fn organization_overview(
        &self,
        force: bool,
    ) -> Result<OrganizationOverview, GitHubError> {
        let mut repositories = Vec::new();
        let mut cursor = None;
        let mut partial = false;
        loop {
            let page = self.repositories(cursor.as_ref(), force).await?;
            repositories.extend(page.items);
            partial |= page.truncated;
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let private_repositories = repositories
            .iter()
            .filter(|r| r.visibility != "public")
            .count() as u64;
        let archived_repositories = repositories.iter().filter(|r| r.archived).count() as u64;
        let stars = repositories.iter().map(|r| r.stars).sum();
        let forks = repositories.iter().map(|r| r.forks).sum();
        let open_items = repositories.iter().map(|r| r.open_items).sum();
        let last_push = repositories
            .iter()
            .filter_map(|r| r.pushed_at.as_ref())
            .max()
            .cloned();
        Ok(OrganizationOverview {
            repositories,
            private_repositories,
            archived_repositories,
            stars,
            forks,
            open_items,
            last_push,
            partial,
        })
    }

    /// Supplementary organization overview insights (members, open PR total via
    /// GraphQL search so REST search quota stays reserved for the workbench,
    /// commits today, and top 10 contributors across the most active repos).
    /// Non-revocation errors degrade gracefully to `None`/empty so the overview
    /// repository list always loads.
    pub async fn organization_insights(
        &self,
        repositories: &[RepositorySummary],
        force: bool,
    ) -> Result<OrganizationInsights, GitHubError> {
        let personal = self.namespace_is_personal(force).await?;
        let scope = if personal {
            format!("user:{}", self.account.organization())
        } else {
            format!("org:{}", self.account.organization())
        };
        let today = jiff::tz::Offset::UTC
            .to_datetime(jiff::Timestamp::now())
            .date()
            .to_string();
        let pr_query = format!("is:pr is:open {scope}");
        let commit_query = format!("{scope} committer-date:>={today}");

        let members_fut = async {
            if personal {
                Ok((Vec::new(), false))
            } else {
                let mut all = Vec::new();
                let mut cursor = None;
                let mut truncated = false;
                for _ in 0..5 {
                    let page = self.organization_members(cursor.as_ref(), force).await?;
                    all.extend(page.items);
                    match page.next {
                        Some(next) if cursor.as_ref() != Some(&next) => {
                            cursor = Some(next);
                        }
                        _ => {
                            cursor = None;
                            break;
                        }
                    }
                }
                if cursor.is_some() {
                    truncated = true;
                }
                Ok((all, truncated))
            }
        };
        let open_prs_fut = self.request(
            ApiRequest::graphql(
                "query NativeOrgOpenPrCount($query:String!) { search(query:$query, type:ISSUE, first:1) { issueCount } }",
                serde_json::json!({ "query": pr_query }),
                false,
            ),
            force,
        );
        let encoded_commit_query = crate::http::encode_component(&commit_query);
        let commits_today_fut = async {
            let mut by_login: BTreeMap<String, u64> = BTreeMap::new();
            let first = match self
                .request(
                    ApiRequest::get(format!(
                        "/search/commits?q={encoded_commit_query}&per_page=100&page=1"
                    )),
                    force,
                )
                .await
            {
                Ok(loaded) => loaded,
                Err(err @ (GitHubError::Authentication | GitHubError::CliUnavailable)) => {
                    return Err(err);
                }
                Err(_) => {
                    return Ok((None, by_login, CommitActivityCoverage::Unavailable));
                }
            };
            let Some(total) = first.value.body["total_count"].as_u64() else {
                return Ok((None, by_login, CommitActivityCoverage::Unavailable));
            };
            let mut incomplete = first.value.body["incomplete_results"]
                .as_bool()
                .unwrap_or(false);
            let mut sampled: u64 = 0;
            let mut last_count: usize = 0;
            if let Some(items) = first.value.body["items"].as_array() {
                tally_commit_authors(items, &mut by_login);
                last_count = items.len();
                sampled = sampled.saturating_add(last_count as u64);
            } else if total > 0 {
                incomplete = true;
            }
            for page in 2..=MAX_COMMIT_SEARCH_PAGES {
                if sampled >= total || last_count < 100 {
                    break;
                }
                match self
                    .request(
                        ApiRequest::get(format!(
                            "/search/commits?q={encoded_commit_query}&per_page=100&page={page}"
                        )),
                        force,
                    )
                    .await
                {
                    Ok(loaded) => {
                        if loaded.value.body["incomplete_results"]
                            .as_bool()
                            .unwrap_or(false)
                        {
                            incomplete = true;
                        }
                        if let Some(items) = loaded.value.body["items"].as_array() {
                            if items.is_empty() {
                                break;
                            }
                            tally_commit_authors(items, &mut by_login);
                            last_count = items.len();
                            sampled = sampled.saturating_add(last_count as u64);
                        } else {
                            incomplete = true;
                            break;
                        }
                    }
                    Err(err @ (GitHubError::Authentication | GitHubError::CliUnavailable)) => {
                        return Err(err);
                    }
                    Err(_) => {
                        incomplete = true;
                        break;
                    }
                }
            }
            let coverage = if incomplete || sampled < total {
                CommitActivityCoverage::Partial { sampled, total }
            } else {
                CommitActivityCoverage::Complete
            };
            Ok((Some(total), by_login, coverage))
        };
        let (members_res, open_prs_res, commits_today_res) =
            futures::join!(members_fut, open_prs_fut, commits_today_fut);

        let (members, members_truncated) = match members_res {
            Ok(pair) => pair,
            Err(err @ (GitHubError::Authentication | GitHubError::CliUnavailable)) => {
                return Err(err);
            }
            Err(_) => (Vec::new(), false),
        };
        let open_prs_count = match open_prs_res {
            Ok(loaded) => loaded.value.body["data"]["search"]["issueCount"].as_u64(),
            Err(err @ (GitHubError::Authentication | GitHubError::CliUnavailable)) => {
                return Err(err);
            }
            Err(_) => None,
        };
        let (commits_today, commits_today_by_login, commits_today_coverage) = commits_today_res?;

        // Aggregate top contributors from up to 3 most-recently-pushed repos.
        let mut active_repos: Vec<&RepositorySummary> =
            repositories.iter().filter(|r| !r.archived).collect();
        active_repos.sort_by(|a, b| b.pushed_at.cmp(&a.pushed_at));
        active_repos.truncate(3);
        let mut totals: BTreeMap<String, (String, u64)> = BTreeMap::new();
        for repo in active_repos {
            let path = format!("{}/contributors?per_page=10", repo.target.api_path());
            if let Ok(loaded) = self.request(ApiRequest::get(path), force).await
                && let Some(arr) = loaded.value.body.as_array()
            {
                for item in arr {
                    if let (Some(login), Some(count)) =
                        (item["login"].as_str(), item["contributions"].as_u64())
                    {
                        let key = login.to_ascii_lowercase();
                        let entry = totals.entry(key).or_insert_with(|| (login.to_string(), 0));
                        entry.1 = entry.1.saturating_add(count);
                    }
                }
            }
        }
        let mut top_contributors: Vec<(String, u64)> = totals.into_values().collect();
        top_contributors.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        top_contributors.truncate(10);

        Ok(OrganizationInsights {
            members,
            members_truncated,
            open_prs_count,
            commits_today,
            commits_today_by_login,
            commits_today_coverage,
            top_contributors,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::github::{AccountScope, ApiRequest, ApiResponse, GitHubClients, Transport};
    use std::sync::Arc;

    #[tokio::test]
    async fn organization_insights_aggregates_commits_today_by_login_and_keeps_members() {
        struct OrgInsightsFixture;
        impl Transport for OrgInsightsFixture {
            fn request<'a>(
                &'a self,
                _: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
            > {
                Box::pin(async move {
                    let body = if request.path == "/users/team" {
                        serde_json::json!({"login": "team", "type": "Organization"})
                    } else if request.path.starts_with("/orgs/team/members") {
                        serde_json::json!([
                            {"login": "Alice", "type": "User"},
                            {"login": "bob", "type": "User"}
                        ])
                    } else if request.path == "/graphql" {
                        serde_json::json!({"data": {"search": {"issueCount": 3}}})
                    } else if request.path.starts_with("/search/commits") {
                        serde_json::json!({
                            "total_count": 3,
                            "items": [
                                {"author": {"login": "Alice"}},
                                {"author": {"login": "Alice"}},
                                {"author": null, "committer": {"login": "Bob"}}
                            ]
                        })
                    } else {
                        serde_json::json!([])
                    };
                    Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body,
                    })
                })
            }
        }

        let client = GitHubClients::with_transport(Arc::new(OrgInsightsFixture))
            .for_account(AccountScope::new("alice", "team").unwrap());
        let insights = client.organization_insights(&[], true).await.unwrap();
        assert_eq!(insights.members.len(), 2);
        assert!(!insights.members_truncated);
        assert_eq!(insights.open_prs_count, Some(3));
        assert_eq!(insights.commits_today, Some(3));
        assert_eq!(
            insights.commits_today_coverage,
            CommitActivityCoverage::Complete
        );
        assert_eq!(insights.commits_today_by_login.get("alice"), Some(&2));
        assert_eq!(insights.commits_today_by_login.get("bob"), Some(&1));
    }

    #[tokio::test]
    async fn organization_insights_paginates_commits_and_reports_partial_or_unavailable_coverage() {
        struct PaginatedFixture {
            mode: &'static str,
        }
        impl Transport for PaginatedFixture {
            fn request<'a>(
                &'a self,
                _: &'a AccountScope,
                request: ApiRequest,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
            > {
                let mode = self.mode;
                Box::pin(async move {
                    if request.path == "/users/team" {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!({"login": "team", "type": "Organization"}),
                        });
                    }
                    if request.path.starts_with("/orgs/team/members") {
                        let page = request
                            .path
                            .split("&page=")
                            .nth(1)
                            .and_then(|s| s.split('&').next())
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(1);
                        let mut headers = BTreeMap::new();
                        if mode == "members_truncated" {
                            headers.insert(
                                "link".into(),
                                format!(
                                    "<https://api.github.com/orgs/team/members?per_page=100&page={}>; rel=\"next\"",
                                    page + 1
                                ),
                            );
                        }
                        return Ok(ApiResponse {
                            status: 200,
                            headers,
                            body: serde_json::json!([
                                {"login": format!("member-p{page}"), "type": "User"}
                            ]),
                        });
                    }
                    if request.path == "/graphql" {
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!({"data": {"search": {"issueCount": 0}}}),
                        });
                    }
                    if request.path.starts_with("/search/commits") {
                        if mode == "unavailable" {
                            return Err(GitHubError::RateLimited {
                                retry_after_seconds: 60,
                            });
                        }
                        let page = request
                            .path
                            .split("&page=")
                            .nth(1)
                            .and_then(|s| s.split('&').next())
                            .and_then(|s| s.parse::<usize>().ok())
                            .unwrap_or(1);
                        if mode == "multi_page_complete" {
                            let items: Vec<_> = if page == 1 {
                                (0..100)
                                    .map(|_| serde_json::json!({"author": {"login": "Alice"}}))
                                    .collect()
                            } else {
                                (0..25)
                                    .map(|_| serde_json::json!({"author": {"login": "Bob"}}))
                                    .collect()
                            };
                            return Ok(ApiResponse {
                                status: 200,
                                headers: BTreeMap::new(),
                                body: serde_json::json!({
                                    "total_count": 125,
                                    "incomplete_results": false,
                                    "items": items
                                }),
                            });
                        }
                        if mode == "partial_page_error" {
                            if page == 1 {
                                let items: Vec<_> = (0..100)
                                    .map(|_| serde_json::json!({"author": {"login": "Alice"}}))
                                    .collect();
                                return Ok(ApiResponse {
                                    status: 200,
                                    headers: BTreeMap::new(),
                                    body: serde_json::json!({
                                        "total_count": 250,
                                        "incomplete_results": false,
                                        "items": items
                                    }),
                                });
                            }
                            return Err(GitHubError::RateLimited {
                                retry_after_seconds: 60,
                            });
                        }
                        // Default for members_truncated mode: empty complete commits.
                        return Ok(ApiResponse {
                            status: 200,
                            headers: BTreeMap::new(),
                            body: serde_json::json!({
                                "total_count": 0,
                                "incomplete_results": false,
                                "items": []
                            }),
                        });
                    }
                    Ok(ApiResponse {
                        status: 200,
                        headers: BTreeMap::new(),
                        body: serde_json::json!([]),
                    })
                })
            }
        }

        // 1. Multi-page commit search (>100 commits) paginates and marks coverage Complete.
        let complete_client = GitHubClients::with_transport(Arc::new(PaginatedFixture {
            mode: "multi_page_complete",
        }))
        .for_account(AccountScope::new("alice", "team").unwrap());
        let complete = complete_client
            .organization_insights(&[], true)
            .await
            .unwrap();
        assert_eq!(complete.commits_today, Some(125));
        assert_eq!(
            complete.commits_today_coverage,
            CommitActivityCoverage::Complete
        );
        assert_eq!(complete.commits_today_by_login.get("alice"), Some(&100));
        assert_eq!(complete.commits_today_by_login.get("bob"), Some(&25));

        // 2. Partial failure on page 2 preserves page 1 counts and reports Partial coverage.
        let partial_client = GitHubClients::with_transport(Arc::new(PaginatedFixture {
            mode: "partial_page_error",
        }))
        .for_account(AccountScope::new("alice", "team").unwrap());
        let partial = partial_client
            .organization_insights(&[], true)
            .await
            .unwrap();
        assert_eq!(partial.commits_today, Some(250));
        assert_eq!(
            partial.commits_today_coverage,
            CommitActivityCoverage::Partial {
                sampled: 100,
                total: 250
            }
        );
        assert_eq!(partial.commits_today_by_login.get("alice"), Some(&100));

        // 3. Initial commit search error reports Unavailable coverage.
        let unavailable_client = GitHubClients::with_transport(Arc::new(PaginatedFixture {
            mode: "unavailable",
        }))
        .for_account(AccountScope::new("alice", "team").unwrap());
        let unavailable = unavailable_client
            .organization_insights(&[], true)
            .await
            .unwrap();
        assert_eq!(unavailable.commits_today, None);
        assert_eq!(
            unavailable.commits_today_coverage,
            CommitActivityCoverage::Unavailable
        );
        assert!(unavailable.commits_today_by_login.is_empty());

        // 4. More than 5 pages of members sets members_truncated = true.
        let truncated_client = GitHubClients::with_transport(Arc::new(PaginatedFixture {
            mode: "members_truncated",
        }))
        .for_account(AccountScope::new("alice", "team").unwrap());
        let truncated = truncated_client
            .organization_insights(&[], true)
            .await
            .unwrap();
        assert_eq!(truncated.members.len(), 5);
        assert!(truncated.members_truncated);
    }
}
