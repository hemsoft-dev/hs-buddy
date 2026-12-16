use serde_json::{Value, json};

use super::browsing::number;
use super::details::{actor, web_url};
use super::pulls::text;
use super::{
    ApiRequest, GitHubClient, GitHubError, GitHubLabel, Page, PageCursor, PullRef, RepositoryRef,
};

#[derive(Debug, Clone)]
pub struct IssueSummary {
    /// GitHub's globally unique numeric issue ID (`id` in REST), when returned.
    pub id: Option<u64>,
    pub repository: RepositoryRef,
    pub number: u64,
    pub title: String,
    pub state: String,
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
    pub labels: Vec<String>,
    pub label_details: Vec<GitHubLabel>,
    pub assignees: Vec<String>,
    pub comment_count: u64,
}

#[derive(Debug, Clone)]
pub struct IssueDetail {
    pub issue: IssueSummary,
    /// GitHub's immutable numeric repository ID for this issue's repository.
    pub repository_id: Option<u64>,
    /// Canonical `owner/repo` verified alongside `repository_id`.
    pub repository_full_name: String,
    pub body: String,
    pub closed_at: Option<String>,
    pub state_reason: Option<String>,
    pub milestone: Option<String>,
    pub due_on: Option<String>,
}

#[derive(Debug, Clone)]
pub struct IssueComment {
    pub id: String,
    pub author: String,
    pub body: String,
    pub created_at: String,
    pub updated_at: String,
    pub url: Option<String>,
}

impl IssueSummary {
    pub fn web_url(&self) -> String {
        format!("{}/issues/{}", self.repository.web_url(), self.number)
    }

    fn parse(repository: &RepositoryRef, value: &Value) -> Result<Self, GitHubError> {
        let issue_number = number(value, "number")?;
        PullRef::new(repository.clone(), issue_number)?;
        let label_details: Vec<GitHubLabel> = value["labels"]
            .as_array()
            .ok_or(GitHubError::InvalidData)?
            .iter()
            .map(|value| {
                if let Some(name) = value.as_str() {
                    Ok(GitHubLabel::new(name, None))
                } else if let Some(name) = value["name"].as_str() {
                    Ok(GitHubLabel::new(name, value["color"].as_str()))
                } else {
                    Err(GitHubError::InvalidData)
                }
            })
            .collect::<Result<_, _>>()?;
        let labels = label_details.iter().map(|l| l.name.clone()).collect();
        Ok(Self {
            id: value["id"].as_u64().filter(|&id| id > 0),
            repository: repository.clone(),
            number: issue_number,
            title: text(value, "title")?.into(),
            state: text(value, "state")?.into(),
            author: actor(value),
            created_at: text(value, "created_at")?.into(),
            updated_at: text(value, "updated_at")?.into(),
            labels,
            label_details,
            assignees: value["assignees"]
                .as_array()
                .ok_or(GitHubError::InvalidData)?
                .iter()
                .map(|v| text(v, "login").map(str::to_string))
                .collect::<Result<_, _>>()?,
            comment_count: number(value, "comments")?,
        })
    }
}

impl GitHubClient {
    pub async fn repository_issues(
        &self,
        repository: &RepositoryRef,
        closed: bool,
        cursor: Option<&PageCursor>,
        force: bool,
    ) -> Result<Page<IssueSummary>, GitHubError> {
        let state = if closed { "closed" } else { "open" };
        let page = self
            .rest_page(
                &format!(
                    "{}/issues?state={state}&sort=updated&direction=desc",
                    repository.api_path()
                ),
                cursor,
                None,
                force,
            )
            .await?;
        // The REST issues collection also contains PRs. Keep its pagination
        // even when a filtered page contains no actual issues.
        Ok(Page {
            items: page
                .items
                .into_iter()
                .filter(|value| value.get("pull_request").is_none())
                .map(|value| IssueSummary::parse(repository, &value))
                .collect::<Result<_, _>>()?,
            next: page.next,
            truncated: page.truncated,
        })
    }

    pub async fn issue(
        &self,
        repository: &RepositoryRef,
        issue_number: u64,
        force: bool,
    ) -> Result<IssueDetail, GitHubError> {
        PullRef::new(repository.clone(), issue_number)?;
        let response = self
            .request(
                ApiRequest::get(format!("{}/issues/{issue_number}", repository.api_path())),
                force,
            )
            .await?
            .value;
        let value = &response.body;
        if value.get("pull_request").is_some() {
            return Err(GitHubError::InvalidResource);
        }
        let issue = IssueSummary::parse(repository, value)?;
        if issue.number != issue_number {
            return Err(GitHubError::InvalidData);
        }
        let (repository_id, repository_full_name) = match self
            .resolve_issue_repository(repository, value, force)
            .await
        {
            Ok(resolved) => resolved,
            // Active correlation mismatch (e.g. same-slug reuse) must fail closed.
            Err(GitHubError::InvalidData) => return Err(GitHubError::InvalidData),
            // Transient/permission GraphQL failures must not block ordinary issue browsing;
            // leaving repository_id as None keeps Ralph handoff disabled (fail-closed).
            Err(_) => (None, repository.full_name()),
        };
        Ok(IssueDetail {
            issue,
            repository_id,
            repository_full_name,
            body: value["body"].as_str().unwrap_or("").into(),
            closed_at: value["closed_at"].as_str().map(Into::into),
            state_reason: value["state_reason"].as_str().map(Into::into),
            milestone: value["milestone"]["title"].as_str().map(Into::into),
            due_on: value["milestone"]["due_on"].as_str().map(Into::into),
        })
    }

    /// Resolves the immutable numeric repository ID for an issue response.
    /// Prefers an embedded `repository.id` when present; otherwise runs a single atomic
    /// GraphQL query returning the repository's `databaseId`, canonical `nameWithOwner`,
    /// and `issue(number).databaseId`, and requires the GraphQL issue `databaseId` to match
    /// the REST issue's globally unique `id`. This defeats same-slug reuse races where
    /// repository A moves and repository B acquires its slug between requests.
    async fn resolve_issue_repository(
        &self,
        repository: &RepositoryRef,
        issue_value: &Value,
        force: bool,
    ) -> Result<(Option<u64>, String), GitHubError> {
        if let Some(embedded_id) = issue_value["repository"]["id"]
            .as_u64()
            .filter(|&id| id > 0)
        {
            let full_name = issue_value["repository"]["full_name"]
                .as_str()
                .filter(|slug| RepositoryRef::parse(slug).is_ok())
                .map(str::to_owned)
                .unwrap_or_else(|| repository.full_name());
            return Ok((Some(embedded_id), full_name));
        }
        let rest_issue_id = issue_value["id"].as_u64().filter(|&id| id > 0);
        let issue_number = number(issue_value, "number")?;
        let query = "query NativeIssueRepository($owner:String!,$repo:String!,$number:Int!) {repository(owner:$owner,name:$repo) {databaseId nameWithOwner issue(number:$number) {databaseId}}}";
        let response = self
            .request(
                ApiRequest::graphql(
                    query,
                    json!({
                        "owner": repository.owner(),
                        "repo": repository.name(),
                        "number": issue_number,
                    }),
                    false,
                ),
                force,
            )
            .await?
            .value;
        let repo_node = &response.body["data"]["repository"];
        if repo_node.is_null() {
            return Err(GitHubError::NotFound);
        }
        let full_name = text(repo_node, "nameWithOwner")?;
        RepositoryRef::parse(full_name)?;
        if let Some(repo_url) = issue_value["repository_url"].as_str() {
            let expected_suffix = format!("/repos/{full_name}");
            let trimmed = repo_url.trim_end_matches('/');
            if !trimmed
                .get(trimmed.len().saturating_sub(expected_suffix.len())..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(&expected_suffix))
            {
                return Err(GitHubError::InvalidData);
            }
        }
        let gql_issue_id = repo_node["issue"]["databaseId"]
            .as_u64()
            .filter(|&id| id > 0);
        match (rest_issue_id, gql_issue_id) {
            (Some(a), Some(b)) if a == b => {}
            _ => return Err(GitHubError::InvalidData),
        }
        let id = repo_node["databaseId"].as_u64().filter(|&id| id > 0);
        Ok((id, full_name.to_owned()))
    }

    pub async fn issue_comments(
        &self,
        repository: &RepositoryRef,
        issue_number: u64,
        cursor: Option<&PageCursor>,
        force: bool,
    ) -> Result<Page<IssueComment>, GitHubError> {
        PullRef::new(repository.clone(), issue_number)?;
        self.rest_page(
            &format!("{}/issues/{issue_number}/comments", repository.api_path()),
            cursor,
            None,
            force,
        )
        .await?
        .map(|value| {
            Ok(IssueComment {
                id: number(&value, "id")?.to_string(),
                author: actor(&value),
                body: text(&value, "body")?.into(),
                created_at: text(&value, "created_at")?.into(),
                updated_at: text(&value, "updated_at")?.into(),
                url: web_url(&value["html_url"]),
            })
        })
    }

    pub async fn repository_counts(
        &self,
        repository: &RepositoryRef,
        force: bool,
    ) -> Result<(u64, u64), GitHubError> {
        let query = "query NativeRepositoryCounts($owner:String!,$repo:String!) {repository(owner:$owner,name:$repo) {issues(states:OPEN,first:1) {totalCount} pullRequests(states:OPEN,first:1) {totalCount}}}";
        let response = self
            .request(
                ApiRequest::graphql(
                    query,
                    json!({"owner":repository.owner(),"repo":repository.name()}),
                    false,
                ),
                force,
            )
            .await?
            .value;
        let value = &response.body["data"]["repository"];
        if value.is_null() {
            return Err(GitHubError::NotFound);
        }
        Ok((
            number(&value["issues"], "totalCount")?,
            number(&value["pullRequests"], "totalCount")?,
        ))
    }
}
