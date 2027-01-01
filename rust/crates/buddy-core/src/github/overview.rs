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

#[derive(Debug, Clone, Default)]
pub struct OrganizationInsights {
    pub members: Vec<UserSummary>,
    pub members_truncated: bool,
    pub open_prs_count: Option<u64>,
    pub commits_today: Option<u64>,
    /// Today's commit counts keyed by lowercased GitHub login (from `/search/commits`).
    pub commits_today_by_login: BTreeMap<String, u64>,
    pub top_contributors: Vec<(String, u64)>,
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
        let commits_today_fut = self.request(
            ApiRequest::get(format!(
                "/search/commits?q={}&per_page=100",
                crate::http::encode_component(&commit_query)
            )),
            force,
        );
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
        let (commits_today, commits_today_by_login) = match commits_today_res {
            Ok(loaded) => {
                let total = loaded.value.body["total_count"].as_u64();
                let mut by_login: BTreeMap<String, u64> = BTreeMap::new();
                if let Some(items) = loaded.value.body["items"].as_array() {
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
                (total, by_login)
            }
            Err(err @ (GitHubError::Authentication | GitHubError::CliUnavailable)) => {
                return Err(err);
            }
            Err(_) => (None, BTreeMap::new()),
        };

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
        assert_eq!(insights.commits_today_by_login.get("alice"), Some(&2));
        assert_eq!(insights.commits_today_by_login.get("bob"), Some(&1));
    }
}
