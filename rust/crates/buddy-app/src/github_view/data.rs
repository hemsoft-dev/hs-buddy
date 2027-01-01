//! Typed navigation and account-scoped loading; no GPUI work on the I/O thread.
pub use buddy_core::data_cache::CachedGitHubRoute as CachedRoute;
use buddy_core::github::*;

/// Persistent cache key for approved read-only list and overview routes.
/// Detail routes (diffs, threads, issue bodies, commits) are never cached.
#[cfg(test)]
pub fn route_cache_key(account: &AccountScope, route: &Route, merged_days: u32) -> Option<String> {
    route_cache_key_for_accounts(
        Some(account),
        std::slice::from_ref(account),
        route,
        merged_days,
    )
}

/// Persistent cache key supporting multi-account merged PR lists as well as
/// single-account org/repo/member/team routes.
pub fn route_cache_key_for_accounts(
    account: Option<&AccountScope>,
    accounts: &[AccountScope],
    route: &Route,
    merged_days: u32,
) -> Option<String> {
    match route {
        Route::Pulls(mode) => {
            if accounts.is_empty() {
                return None;
            }
            let keys: Vec<String> = accounts.iter().map(AccountScope::key).collect();
            Some(buddy_core::data_cache::merged_pulls_cache_key(
                &keys,
                mode.key(),
                merged_days,
            ))
        }
        Route::Repositories => Some(format!("org-repos:{}", account?.key())),
        Route::Organization => Some(format!("org-overview:{}", account?.key())),
        Route::Members => Some(format!("org-members:{}", account?.key())),
        Route::Teams => Some(format!("org-teams:{}", account?.key())),
        Route::User(login, UserTab::Activity) => Some(
            buddy_core::data_cache::user_activity_cache_key(&account?.key(), login),
        ),
        _ => None,
    }
}

/// Reconstruct a [`PageData`] view model from a validated [`CachedRoute`].
pub fn page_from_cached(account: Option<&AccountScope>, cached: CachedRoute) -> PageData {
    let mut data = PageData::default();
    match cached {
        CachedRoute::MergedPulls {
            mode,
            items,
            truncated,
        } => {
            data.title = mode.label().into();
            data.rows = items
                .into_iter()
                .map(|item| pull_row(item.account, item.pull))
                .collect();
            if truncated {
                data.warnings.push(
                    "Search is limited to 1,000 results. Narrow the search on GitHub for older items."
                        .into(),
                );
            }
        }
        CachedRoute::Pulls {
            mode,
            items,
            truncated,
        } => {
            data.title = mode.label().into();
            if let Some(account) = account {
                data.rows = items
                    .into_iter()
                    .map(|pull| pull_row(account.clone(), pull))
                    .collect();
            }
            if truncated {
                data.warnings.push(
                    "Search is limited to 1,000 results. Narrow the search on GitHub for older items."
                        .into(),
                );
            }
        }
        CachedRoute::Repositories { page } => {
            data.title = "Repositories".into();
            data.paged(page, repository_row);
        }
        CachedRoute::Organization { overview } => {
            data.title = account.map(AccountScope::organization).unwrap_or("").into();
            data.description = Some(format!(
                "{} repositories · {} private or internal · {} archived · {} stars · {} forks · {} open issues and PRs · last push {}",
                overview.repositories.len(),
                overview.private_repositories,
                overview.archived_repositories,
                overview.stars,
                overview.forks,
                overview.open_items,
                overview.last_push.as_deref().unwrap_or("unknown")
            ));
            data.rows = overview
                .repositories
                .iter()
                .cloned()
                .map(repository_row)
                .collect();
            data.repositories = overview.repositories;
            if overview.partial {
                data.warnings.push(
                    "Repository totals are partial. Open GitHub for the complete organization."
                        .into(),
                );
            }
        }
        CachedRoute::Members { page } => {
            data.title = "Organization members".into();
            data.paged(page, user_row);
        }
        CachedRoute::Teams { page } => {
            data.title = "Teams".into();
            data.paged(page, team_row);
        }
        CachedRoute::UserActivity { page } => {
            data.title = "Activity".into();
            data.paged(page, user_event_row);
        }
    }
    data
}

fn user_event_row(event: UserEvent) -> Row {
    let mut row = Row::text(
        format!("{} {}", event.kind, event.action.unwrap_or_default()),
        format!("{} · {}", event.repository.full_name(), event.created_at),
    );
    row.body = Some(event.title);
    row.url = event.url;
    row
}

fn team_row(team: TeamSummary) -> Row {
    let mut row = Row::text(team.name, team.description.unwrap_or_default());
    row.url = team.url;
    row.route = Some(Route::Team(team.slug));
    row
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    Pulls(PrMode),
    Repositories,
    Organization,
    Members,
    Teams,
    Team(String),
    Repository(RepositoryRef, RepoTab),
    Pull(PullRef, PullTab),
    Thread(ThreadRefKey),
    Issue(RepositoryRef, u64),
    Commit(RepositoryRef, String),
    User(String, UserTab),
}

// A thread route carries the bound handle, but equality compares its identity.
#[derive(Debug, Clone)]
pub struct ThreadRefKey(pub ThreadRef);
impl PartialEq for ThreadRefKey {
    fn eq(&self, other: &Self) -> bool {
        self.0.id() == other.0.id() && self.0.pull() == other.0.pull()
    }
}
impl Eq for ThreadRefKey {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepoTab {
    Overview,
    Pulls,
    ClosedPulls,
    Issues,
    ClosedIssues,
    Commits,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PullTab {
    Conversation,
    Reviews,
    Commits,
    Checks,
    Files,
    Threads,
    History,
    /// Electron's AI Reviews section: this PR's saved review runs.
    AiReviews,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserTab {
    Overview,
    Authored,
    Reviewed,
    Activity,
    Teams,
}

impl Route {
    pub fn key(&self) -> String {
        match self {
            Self::Pull(pull, tab) => format!("{}:{tab:?}", pull.key()),
            Self::Thread(thread) => format!("{}:thread:{}", thread.0.pull().key(), thread.0.id()),
            _ => format!("{self:?}"),
        }
    }
}

#[derive(Clone)]
pub struct Row {
    pub title: String,
    pub detail: String,
    pub body: Option<String>,
    pub route: Option<Route>,
    /// The configured account that produced this row, when navigating from a
    /// multi-account list must bind the destination to that source account.
    pub account: Option<AccountScope>,
    pub author: Option<String>,
    /// Validated GitHub avatar URL for `author` (or fallback login) when available.
    pub avatar_url: Option<String>,
    pub url: Option<String>,
    pub comment: Option<CommentRef>,
    /// Typed reaction groups for `Route::Thread` comment rows.
    pub reactions: Vec<buddy_core::github::ReactionGroup>,
    pub thread: Option<ThreadRef>,
    pub resolved: bool,
    /// The PR a PR-list row can act on: approve, request reviews, copy its link.
    pub listed: Option<ListedPull>,
    /// The issue an issue-list row's menu acts on.
    pub issue: Option<ListedIssue>,
    /// Optional colored GitHub labels for PR and issue rows.
    pub labels: Vec<buddy_core::github::GitHubLabel>,
    /// Optional assignee logins for issue rows.
    pub assignees: Vec<String>,
    /// Optional repository target and exact-case `owner/repo` for bookmarking from repo rows.
    pub repo_bookmark: Option<(RepositoryRef, String)>,
    /// Optional unified diff hunk for review thread comments (`Route::Thread`).
    pub diff_hunk: Option<String>,
    /// Structured PR list metadata for card badges and table columns.
    pub pull_meta: Option<PullRowMeta>,
    /// Structured issue list metadata for card badges and table columns.
    pub issue_meta: Option<IssueRowMeta>,
}

/// Structured PR metadata carried by list rows for card badges and table columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRowMeta {
    pub repo_display: String,
    pub state: String,
    pub draft: bool,
    pub updated_at: String,
    pub merged_at: Option<String>,
    pub head_branch: String,
    pub base_branch: String,
    pub approval_count: Option<usize>,
    pub assignee_count: Option<u64>,
    pub i_approved: bool,
    pub threads_resolved: Option<u64>,
    pub threads_unresolved: Option<u64>,
    pub thread_count: u64,
}

/// Structured issue metadata carried by list rows for card badges and table columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueRowMeta {
    pub state: String,
    pub updated_at: String,
    pub comment_count: u64,
}

/// Structured repository overview metadata (topics, license, size, dates, flags).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoOverviewMeta {
    pub visibility: String,
    pub fork: bool,
    pub archived: bool,
    pub license: Option<String>,
    pub size_kb: u64,
    pub updated_at: String,
    pub pushed_at: Option<String>,
    pub topics: Vec<String>,
}

/// Structured commit detail metadata (parent links and change totals).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitMeta {
    pub parents: Vec<(RepositoryRef, String)>,
    pub additions: u64,
    pub deletions: u64,
    pub total_changes: u64,
}

/// Structured issue detail metadata (colored labels, assignees, milestone, dates).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueDetailMeta {
    pub state: String,
    pub state_reason: Option<String>,
    pub author: String,
    pub labels: Vec<buddy_core::github::GitHubLabel>,
    pub assignees: Vec<String>,
    pub milestone: Option<String>,
    pub due_on: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub closed_at: Option<String>,
}

/// What an issue list row needs for Electron's issue menu (IssueContextMenu.tsx).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedIssue {
    pub id: Option<u64>,
    pub repository: RepositoryRef,
    pub number: u64,
    pub title: String,
    pub open: bool,
}

/// What a PR list row needs to approve its PR or offer Electron's card menu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPull {
    /// The configured GitHub account whose search returned this PR row.
    pub account: AccountScope,
    pub target: PullRef,
    /// Validated original-case `owner/repo` when available, for Electron bookmark interop.
    pub repo_full_name: Option<String>,
    /// The head the list showed; an approval pins it, as the PR page's does.
    pub head_sha: String,
    pub open: bool,
    pub i_approved: bool,
    /// The PR's review threads, resolved or not, as the list read them.
    pub threads: u64,
}
impl Row {
    pub fn text(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            body: None,
            route: None,
            account: None,
            author: None,
            avatar_url: None,
            url: None,
            comment: None,
            reactions: Vec::new(),
            thread: None,
            resolved: false,
            listed: None,
            issue: None,
            labels: Vec::new(),
            assignees: Vec::new(),
            repo_bookmark: None,
            diff_hunk: None,
            pull_meta: None,
            issue_meta: None,
        }
    }
}

/// An issue's title, body, and immutable repository binding for Ralph handoff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueHandoff {
    pub title: String,
    pub body: String,
    pub binding: Option<buddy_core::ralph::binding::GitHubBinding>,
}

#[derive(Default)]
pub struct PageData {
    pub title: String,
    pub description: Option<String>,
    pub rows: Vec<Row>,
    pub next: Option<PageCursor>,
    pub warnings: Vec<String>,
    pub pull: Option<PullSummary>,
    pub coderabbit: Option<bool>,
    pub contribution_days: Vec<ContributionDay>,
    /// An issue's title, body, and repository identity, for starting a Ralph loop on it.
    pub issue: Option<IssueHandoff>,
    /// The organization overview's repositories, which its workbench ranks
    /// recent activity against once the list is shown.
    pub repositories: Vec<RepositorySummary>,
    /// Verified open issue/PR counts for a loaded repository overview (`repo-counts:`).
    pub repo_counts: Option<(RepositoryRef, buddy_core::data_cache::CachedRepoCounts)>,
    /// Original-case `owner/repo` for the loaded repository route, for bookmarks and view-mode keys.
    pub repo_display_name: Option<String>,
    /// Compact repository overview metadata (badges, topics, license, size, dates).
    pub repo_facts: Option<RepoOverviewMeta>,
    /// Commit parent links and change totals for `Route::Commit`.
    pub commit_meta: Option<CommitMeta>,
    /// Issue detail metadata (colored labels, assignees, milestone, dates) for `Route::Issue`.
    pub issue_meta: Option<IssueDetailMeta>,
    /// Merged PR Conversation data (comments, review summaries, review threads) for `PullTab::Conversation`.
    pub pr_conversation: Option<super::pr_detail::PrConversationData>,
    /// Grouped PR Checks rollup (runs + statuses with counts) for `PullTab::Checks`.
    pub pr_checks: Option<buddy_core::github::CheckRollup>,
    /// Typed changed files for expandable per-file diffs on `PullTab::Files` and `Route::Commit`.
    pub pr_files: Option<Vec<buddy_core::github::FileDiff>>,
    /// Organization overview metrics, top contributors, and member roster for `Route::Organization`.
    pub org_overview: Option<super::org_user::OrgOverviewMeta>,
    /// User overview metrics, active repos, and Copilot seat/usage for `Route::User(_, UserTab::Overview)`.
    pub user_overview: Option<super::org_user::UserOverviewMeta>,
}
impl PageData {
    fn paged<T>(&mut self, page: Page<T>, map: impl Fn(T) -> Row) {
        self.next = page.next;
        self.rows.extend(page.items.into_iter().map(map));
        if page.truncated {
            self.warnings.push(
                "GitHub's page limit was reached. Open GitHub for the remaining items.".into(),
            );
        }
    }
}

pub(super) fn pull_row(account: AccountScope, pull: PullSummary) -> Row {
    let timestamp = pull
        .merged_at
        .as_deref()
        .map(|date| format!("merged {date}"))
        .unwrap_or_else(|| format!("updated {}", pull.updated_at));
    let repo_display = pull
        .repo_full_name
        .clone()
        .unwrap_or_else(|| pull.target.repository.full_name());
    let mut row = Row::text(
        format!("#{} {}", pull.target.number, pull.title),
        format!(
            "{} · {} · @{} · {} → {} · {}",
            repo_display, pull.state, pull.author, pull.head_branch, pull.base_branch, timestamp
        ),
    );
    row.account = Some(account.clone());
    row.author = Some(pull.author);
    row.avatar_url = pull.author_avatar_url;
    row.url = Some(pull.target.web_url());
    row.labels = pull.labels;
    row.pull_meta = Some(PullRowMeta {
        repo_display: repo_display.clone(),
        state: pull.state.clone(),
        draft: pull.draft,
        updated_at: pull.updated_at,
        merged_at: pull.merged_at,
        head_branch: pull.head_branch,
        base_branch: pull.base_branch,
        approval_count: pull.approval_count,
        assignee_count: pull.assignee_count,
        i_approved: pull.i_approved,
        threads_resolved: pull.threads_resolved,
        threads_unresolved: pull.threads_unresolved,
        thread_count: pull.thread_count,
    });
    row.listed = Some(ListedPull {
        account,
        target: pull.target.clone(),
        repo_full_name: pull.repo_full_name,
        head_sha: pull.head_sha,
        open: pull.state == "OPEN",
        i_approved: pull.i_approved,
        threads: pull.thread_count,
    });
    row.route = Some(Route::Pull(pull.target, PullTab::Conversation));
    row
}
/// An issue list row: its title opens the issue page and its menu is
/// Electron's issue menu.
pub(super) fn issue_row(repo: &RepositoryRef, issue: IssueSummary) -> Row {
    let mut row = Row::text(
        format!("#{} {}", issue.number, issue.title),
        format!(
            "{} · @{} · {} comments · updated {}",
            issue.state, issue.author, issue.comment_count, issue.updated_at
        ),
    );
    row.labels = issue.label_details;
    row.assignees = issue.assignees;
    row.issue_meta = Some(IssueRowMeta {
        state: issue.state.clone(),
        updated_at: issue.updated_at,
        comment_count: issue.comment_count,
    });
    row.issue = Some(ListedIssue {
        id: issue.id,
        repository: repo.clone(),
        number: issue.number,
        title: issue.title,
        open: issue.state.eq_ignore_ascii_case("open"),
    });
    row.author = Some(issue.author);
    row.route = Some(Route::Issue(repo.clone(), issue.number));
    row.url = Some(format!("{}/issues/{}", repo.web_url(), issue.number));
    row
}

fn repository_row(repo: RepositorySummary) -> Row {
    let display = repo.full_name.clone();
    let mut row = Row::text(
        repo.full_name,
        format!(
            "{} · {} · {} stars{}",
            repo.visibility,
            repo.language.as_deref().unwrap_or("No primary language"),
            repo.stars,
            if repo.archived { " · archived" } else { "" }
        ),
    );
    row.body = repo.description;
    row.url = Some(repo.target.web_url());
    row.repo_bookmark = Some((repo.target.clone(), display));
    row.route = Some(Route::Repository(repo.target, RepoTab::Overview));
    row
}
fn user_row(user: UserSummary) -> Row {
    let mut row = Row::text(user.login.clone(), user.name.unwrap_or(user.kind));
    row.author = Some(user.login.clone());
    row.avatar_url = user.avatar_url;
    row.url = user.url;
    row.route = Some(Route::User(user.login, UserTab::Overview));
    row
}
fn commit_row(commit: Commit) -> Row {
    let mut message = commit.message.lines();
    let mut row = Row::text(
        message.next().unwrap_or("").to_string(),
        format!("{} · {} · {}", commit.sha, commit.author, commit.date),
    );
    // Only populate `row.author` when GitHub linked a verified login so raw Git
    // display names never become profile links or unrelated avatar lookups.
    row.author = commit.author_login;
    row.avatar_url = commit.author_avatar_url;
    let body = message.collect::<Vec<_>>().join("\n");
    if !body.trim().is_empty() {
        row.body = Some(body.trim_matches('\n').to_string());
    }
    row.url = commit.url;
    row.route = Some(Route::Commit(commit.repository, commit.sha));
    row
}
fn comment_row(comment: Comment) -> Row {
    let mut row = Row::text(
        comment.author.clone(),
        format!("{} · updated {}", comment.created_at, comment.updated_at),
    );
    row.author = Some(comment.author);
    row.avatar_url = comment.author_avatar_url;
    row.diff_hunk = comment.diff_hunk;
    row.body = Some(comment.body);
    row.url = comment.url;
    row.reactions = comment.reactions;
    row.comment = Some(comment.reference);
    row
}
fn file_row(file: FileDiff) -> Row {
    let mut row = Row::text(
        file.filename,
        format!(
            "{} · +{} −{}{}",
            file.status,
            file.additions,
            file.deletions,
            file.previous_filename
                .map(|name| format!(" · renamed from {name}"))
                .unwrap_or_default()
        ),
    );
    row.url = file.url;
    row.body = Some(file.patch.unwrap_or_else(|| {
        "Patch unavailable for this binary or large file. Open it on GitHub.".into()
    }));
    row
}

/// Load a PR list mode across all configured accounts, preserving each row's
/// source account for downstream actions and cache hydration.
pub async fn load_pulls_with_cache(
    clients: GitHubClients,
    accounts: Vec<AccountScope>,
    mode: PrMode,
    force: bool,
    merged_days: u32,
) -> Result<(PageData, Option<CachedRoute>, Vec<AccountScope>), MultiAccountPullError> {
    let mut data = PageData {
        title: mode.label().into(),
        ..Default::default()
    };
    let result = clients
        .pull_requests_all(&accounts, mode, merged_days, force)
        .await?;
    let cached = if result.warnings.is_empty() {
        let items = result
            .items
            .iter()
            .cloned()
            .map(|mut item| {
                item.pull.body = None;
                item
            })
            .collect();
        Some(CachedRoute::MergedPulls {
            mode,
            items,
            truncated: result.truncated,
        })
    } else {
        None
    };
    data.rows = result
        .items
        .into_iter()
        .map(|item| pull_row(item.account, item.pull))
        .collect();
    data.warnings = result.warnings;
    if result.truncated {
        data.warnings.push(
            "Search is limited to 1,000 results. Narrow the search on GitHub for older items."
                .into(),
        );
    }
    Ok((data, cached, result.revoked_accounts))
}

pub async fn load_with_cache(
    client: GitHubClient,
    route: Route,
    cursor: Option<PageCursor>,
    force: bool,
    merged_days: u32,
    enterprise_slug: Option<String>,
) -> Result<(PageData, Option<CachedRoute>), GitHubError> {
    let mut data = PageData::default();
    let mut cached = None;
    let after = cursor.as_ref();
    match route {
        Route::Pulls(mode) => {
            data.title = mode.label().into();
            let result = client.pull_requests(mode, merged_days, force).await?;
            if result.warnings.is_empty() {
                let items = result
                    .items
                    .iter()
                    .cloned()
                    .map(|mut pull| {
                        pull.body = None;
                        AccountPull {
                            account: client.account.clone(),
                            pull,
                        }
                    })
                    .collect();
                cached = Some(CachedRoute::MergedPulls {
                    mode,
                    items,
                    truncated: result.truncated,
                });
            }
            let account = client.account.clone();
            data.rows = result
                .items
                .into_iter()
                .map(|pull| pull_row(account.clone(), pull))
                .collect();
            data.warnings = result
                .warnings
                .into_iter()
                .map(|error| error.to_string())
                .collect();
            if result.truncated {
                data.warnings.push("Search is limited to 1,000 results. Narrow the search on GitHub for older items.".into());
            }
        }
        Route::Repositories => {
            data.title = "Repositories".into();
            let page = client.repositories(after, force).await?;
            if after.is_none() {
                cached = Some(CachedRoute::Repositories { page: page.clone() });
            }
            data.paged(page, repository_row);
        }
        Route::Organization => {
            data.title = client.account.organization().into();
            let org = client.organization_overview(force).await?;
            cached = Some(CachedRoute::Organization {
                overview: org.clone(),
            });
            data.description = Some(format!(
                "{} repositories · {} private or internal · {} archived · {} stars · {} forks · {} open issues and PRs · last push {}",
                org.repositories.len(),
                org.private_repositories,
                org.archived_repositories,
                org.stars,
                org.forks,
                org.open_items,
                org.last_push.as_deref().unwrap_or("unknown")
            ));
            // The quota gauge, workbench, and supplementary org insights are read
            // on their own, so they never delay or fail the repository list.
            data.org_overview = Some(super::org_user::OrgOverviewMeta {
                repo_count: org.repositories.len(),
                stars: org.stars,
                insights: Default::default(),
            });
            data.rows = org
                .repositories
                .iter()
                .cloned()
                .map(repository_row)
                .collect();
            data.repositories = org.repositories;
            if org.partial {
                data.warnings.push(
                    "Repository totals are partial. Open GitHub for the complete organization."
                        .into(),
                );
            }
        }
        Route::Members => {
            data.title = "Organization members".into();
            let page = client.organization_members(after, force).await?;
            if after.is_none() {
                cached = Some(CachedRoute::Members { page: page.clone() });
            }
            data.paged(page, user_row);
        }
        Route::Teams => {
            data.title = "Teams".into();
            let page = client.organization_teams(after, force).await?;
            if after.is_none() {
                cached = Some(CachedRoute::Teams { page: page.clone() });
            }
            data.paged(page, team_row);
        }
        Route::Team(slug) => {
            let team = client.team(&slug, force).await?;
            data.title = team.name;
            data.description = team.description;
            data.paged(client.team_members(&slug, after, force).await?, user_row);
        }
        Route::Repository(repo, tab) => {
            data.title = repo.full_name();
            match tab {
                RepoTab::Overview => {
                    let detail = client.repository_detail(&repo, force).await?;
                    if detail.open_issues.is_some() || detail.open_prs.is_some() {
                        data.repo_counts = Some((
                            repo.clone(),
                            buddy_core::data_cache::CachedRepoCounts {
                                open_issues: detail.open_issues,
                                open_prs: detail.open_prs,
                            },
                        ));
                    }
                    let summary = detail.repository;
                    data.repo_display_name = Some(summary.full_name.clone());
                    data.repo_facts = Some(RepoOverviewMeta {
                        visibility: summary.visibility.clone(),
                        fork: summary.fork,
                        archived: summary.archived,
                        license: summary.license.clone(),
                        size_kb: summary.size_kb,
                        updated_at: summary.updated_at.clone(),
                        pushed_at: summary.pushed_at.clone(),
                        topics: summary.topics.clone(),
                    });
                    data.description = summary.description;
                    data.warnings = detail.warnings;
                    data.rows.push(Row::text("Repository",format!("{} · branch {} · {} stars · {} forks · {} watchers · {} open issues · {} open PRs",summary.visibility,summary.default_branch.as_deref().unwrap_or("none"),summary.stars,summary.forks,summary.watchers.map(|n|n.to_string()).unwrap_or("unavailable".into()),detail.open_issues.map(|n|n.to_string()).unwrap_or("unavailable".into()),detail.open_prs.map(|n|n.to_string()).unwrap_or("unavailable".into()))));
                    data.rows.push(Row::text(
                        "Languages",
                        format_language_percentages(&detail.languages),
                    ));
                    if let Some(workflow) = detail.latest_workflow {
                        let mut row = Row::text(
                            workflow.name,
                            format!(
                                "{} · {} · {}",
                                workflow.status,
                                workflow.conclusion.unwrap_or("pending".into()),
                                workflow.created_at
                            ),
                        );
                        row.url = workflow.url;
                        data.rows.push(row);
                    }
                    for contributor in detail.contributors {
                        let mut row = user_row(contributor.user);
                        row.detail = format!("{} contributions", contributor.contributions);
                        data.rows.push(row);
                    }
                    data.rows
                        .extend(detail.recent_commits.into_iter().map(commit_row));
                    if let Some(url) = summary.homepage {
                        let mut row = Row::text("Homepage", url.clone());
                        row.url = Some(url);
                        data.rows.push(row);
                    }
                }
                RepoTab::Pulls | RepoTab::ClosedPulls => {
                    let account = client.account.clone();
                    let page = client
                        .repository_pull_requests(&repo, tab == RepoTab::ClosedPulls, after, force)
                        .await?;
                    if let Some(full_name) = page
                        .items
                        .first()
                        .and_then(|pull| pull.repo_full_name.clone())
                    {
                        data.repo_display_name = Some(full_name);
                    }
                    data.paged(page, |pull| pull_row(account.clone(), pull));
                }
                RepoTab::Issues | RepoTab::ClosedIssues => data.paged(
                    client
                        .repository_issues(&repo, tab == RepoTab::ClosedIssues, after, force)
                        .await?,
                    |issue| issue_row(&repo, issue),
                ),
                RepoTab::Commits => data.paged(
                    client.repository_commits(&repo, after, force).await?,
                    commit_row,
                ),
            }
        }
        Route::Pull(pull, tab) => {
            let summary = client.pull(&pull, force).await?;
            data.title = format!("#{} {}", pull.number, summary.title);
            data.description = summary.body.clone();
            data.coderabbit = client
                .repository_has_coderabbit(&pull.repository, force)
                .await
                .ok();
            match tab {
                // The Last AI review banner is read after the page is shown
                // (`GitHubView::ensure_reviews`), so it never holds it back.
                PullTab::Conversation => {
                    if after.is_none() {
                        let (comments_res, reviews_res, threads_res) = tokio::join!(
                            client.pull_comments(&pull, None, force),
                            client.pull_reviews(&pull, None, force),
                            client.pull_threads(&pull, None, force),
                        );
                        let comments_page = comments_res?;
                        let is_revocation = |err: &GitHubError| {
                            matches!(
                                err,
                                GitHubError::Authentication
                                    | GitHubError::Denied
                                    | GitHubError::CliUnavailable
                            )
                        };
                        let (reviews, reviews_next) = match reviews_res {
                            Ok(page) => (page.items, page.next),
                            Err(err) if is_revocation(&err) => return Err(err),
                            Err(_) => (Vec::new(), None),
                        };
                        let (threads, threads_next) = match threads_res {
                            Ok(page) => (page.items, page.next),
                            Err(err) if is_revocation(&err) => return Err(err),
                            Err(_) => (Vec::new(), None),
                        };
                        let conv_comments = comments_page.items.clone();
                        let comments_next = comments_page.next.clone();
                        data.paged(comments_page, comment_row);
                        data.pr_conversation = Some(super::pr_detail::PrConversationData {
                            comments: conv_comments,
                            comments_next,
                            reviews,
                            reviews_next,
                            threads,
                            threads_next,
                        });
                    } else {
                        data.paged(
                            client.pull_comments(&pull, after, force).await?,
                            comment_row,
                        );
                    }
                }
                // The AI Reviews tab's runs are read after the page, in the
                // review state it shares with the banner (`ensure_reviews`).
                PullTab::AiReviews => {}
                PullTab::Reviews => {
                    data.paged(client.pull_reviews(&pull, after, force).await?, |review| {
                        let mut row = Row::text(
                            review.author.clone(),
                            format!(
                                "{} · {}",
                                review.state,
                                review.submitted_at.unwrap_or_default()
                            ),
                        );
                        row.author = Some(review.author);
                        row.avatar_url = review.author_avatar_url;
                        row.body = Some(review.body);
                        row.url = review.url;
                        row
                    })
                }
                PullTab::Commits => {
                    data.paged(client.pull_commits(&pull, after, force).await?, commit_row)
                }
                PullTab::Files => {
                    let page = client.pull_files(&pull, after, force).await?;
                    data.pr_files = Some(page.items.clone());
                    data.paged(page, file_row);
                }
                PullTab::Threads => {
                    data.paged(client.pull_threads(&pull, after, force).await?, |thread| {
                        let mut row = Row::text(
                            thread.path.clone().unwrap_or("Review thread".into()),
                            format!(
                                "{} · line {}{}",
                                if thread.resolved {
                                    "Resolved"
                                } else {
                                    "Unresolved"
                                },
                                thread
                                    .line
                                    .map(|n| n.to_string())
                                    .unwrap_or("unknown".into()),
                                if thread.outdated { " · outdated" } else { "" }
                            ),
                        );
                        row.diff_hunk = thread
                            .comments
                            .items
                            .first()
                            .and_then(|c| c.diff_hunk.clone());
                        row.body = Some(
                            thread
                                .comments
                                .items
                                .iter()
                                .map(|comment| format!("**@{}**: {}", comment.author, comment.body))
                                .collect::<Vec<_>>()
                                .join("\n\n"),
                        );
                        if thread.comments.next.is_some() {
                            row.detail.push_str(
                                " · more comments available; open the thread to continue",
                            );
                        }
                        row.route = Some(Route::Thread(ThreadRefKey(thread.reference.clone())));
                        row.thread = Some(thread.reference);
                        row.resolved = thread.resolved;
                        row
                    })
                }
                PullTab::Checks => {
                    let checks = client.pull_checks(&pull, &summary.head_sha, force).await?;
                    data.rows.push(Row::text(
                        format!("Checks: {}", checks.state()),
                        format!("Head {}", checks.head_sha),
                    ));
                    if checks.partial {
                        data.warnings.push(
                            "Some check pages were unavailable. This is a partial result.".into(),
                        );
                    }
                    for check in &checks.checks {
                        let mut row = Row::text(
                            check.name.clone(),
                            format!(
                                "{} · {} · {}",
                                check.app.clone().unwrap_or("Unknown provider".into()),
                                check.state,
                                check.conclusion.clone().unwrap_or("pending".into())
                            ),
                        );
                        row.url = check.url.clone();
                        data.rows.push(row);
                    }
                    data.pr_checks = Some(checks);
                }
                PullTab::History => {
                    data.paged(client.pull_history(&pull, after, force).await?, |event| {
                        let mut row =
                            Row::text(event.kind, format!("{} · {}", event.author, event.date));
                        row.body = Some(event.body);
                        row.url = event.url;
                        row
                    })
                }
            }
            data.pull = Some(summary);
        }
        Route::Thread(thread) => {
            data.title = "Review thread".into();
            data.paged(
                client.thread_comments(&thread.0, after, force).await?,
                comment_row,
            );
        }
        Route::Issue(repo, number) => {
            let detail = client.issue(&repo, number, force).await?;
            data.title = format!("#{} {}", number, detail.issue.title);
            let binding = detail.repository_id.and_then(|id| {
                buddy_core::ralph::binding::GitHubBinding::new(
                    id,
                    detail.repository_full_name.clone(),
                )
                .ok()
            });
            data.issue = Some(IssueHandoff {
                title: detail.issue.title.clone(),
                body: detail.body.clone(),
                binding,
            });
            data.issue_meta = Some(IssueDetailMeta {
                state: detail.issue.state.clone(),
                state_reason: detail.state_reason.clone(),
                author: detail.issue.author.clone(),
                labels: detail.issue.label_details.clone(),
                assignees: detail.issue.assignees.clone(),
                milestone: detail.milestone.clone(),
                due_on: detail.due_on.clone(),
                created_at: detail.issue.created_at.clone(),
                updated_at: detail.issue.updated_at.clone(),
                closed_at: detail.closed_at.clone(),
            });
            data.description = Some(format!(
                "{} · @{}\n\n{}",
                detail.issue.state, detail.issue.author, detail.body
            ));
            data.paged(
                client.issue_comments(&repo, number, after, force).await?,
                |comment| {
                    let mut row = Row::text(
                        comment.author.clone(),
                        format!("{} · updated {}", comment.created_at, comment.updated_at),
                    );
                    row.author = Some(comment.author);
                    row.body = Some(comment.body);
                    row.url = comment.url;
                    row
                },
            );
        }
        Route::Commit(repo, sha) => {
            let detail = client.commit(&repo, &sha, force).await?;
            data.title = detail
                .commit
                .message
                .lines()
                .next()
                .unwrap_or("Commit")
                .into();
            data.commit_meta = Some(CommitMeta {
                parents: detail
                    .parents
                    .into_iter()
                    .map(|parent_sha| (repo.clone(), parent_sha))
                    .collect(),
                additions: detail.additions,
                deletions: detail.deletions,
                total_changes: detail.total,
            });
            data.description = Some(format!(
                "{}\n{} · {} · +{} −{}\n\n{}",
                sha,
                detail.commit.author,
                detail.commit.date,
                detail.additions,
                detail.deletions,
                detail.commit.message
            ));
            let page = client.commit_files(&repo, &sha, after, force).await?;
            data.pr_files = Some(page.items.clone());
            data.paged(page, file_row);
        }
        Route::User(login, tab) => {
            let profile = client.user_profile(&login, force).await?;
            data.title = profile.user.name.clone().unwrap_or(login.clone());
            match tab {
                UserTab::Overview => {
                    data.description = Some(format!(
                        "@{} · {} followers · {} following · {} public repositories\n{}\n{} · {} · {}",
                        login,
                        profile.followers,
                        profile.following,
                        profile.public_repositories,
                        profile.bio.unwrap_or_default(),
                        profile.company.unwrap_or_default(),
                        profile.location.unwrap_or_default(),
                        profile.email.unwrap_or_default()
                    ));
                    let (contrib_res, role_res, prs_res, events_res, seat_res, usage_res) = tokio::join!(
                        client.user_contributions(&login, force),
                        client.user_org_role(&login, force),
                        client.user_pull_requests(&login, false, force),
                        client.user_events(&login, None, force),
                        client.user_copilot_seat(&login, force),
                        client.user_copilot_premium_usage(
                            &login,
                            enterprise_slug.as_deref(),
                            force,
                        ),
                    );
                    let mut commits_today = 0u64;
                    match contrib_res {
                        Ok(calendar) => {
                            let today = jiff::tz::Offset::UTC
                                .to_datetime(jiff::Timestamp::now())
                                .date()
                                .to_string();
                            commits_today = calendar
                                .days
                                .iter()
                                .find(|d| d.date == today)
                                .or_else(|| calendar.days.last())
                                .map(|d| d.count)
                                .unwrap_or(0);
                            data.rows.push(Row::text(
                                "Contributions",
                                format!(
                                    "{} in the last year · {} {}",
                                    calendar.total,
                                    calendar.status_emoji.unwrap_or_default(),
                                    calendar.status_message.unwrap_or_default()
                                ),
                            ));
                            data.contribution_days = calendar.days;
                        }
                        Err(error) => data.warnings.push(error.to_string()),
                    }
                    let role = match role_res {
                        Ok(Some(role)) => {
                            data.rows.push(Row::text("Organization role", role.clone()));
                            Some(role)
                        }
                        Ok(None) => None,
                        Err(error) => {
                            data.warnings.push(error.to_string());
                            None
                        }
                    };
                    let mut open_prs = 0usize;
                    let mut merged_90d = 0usize;
                    let mut active_repos: Vec<RepositoryRef> = Vec::new();
                    let mut seen_repos = std::collections::HashSet::new();
                    if let Ok(prs) = prs_res {
                        for pr in &prs.items {
                            if pr.state == "OPEN" {
                                open_prs += 1;
                            } else if pr.merged_at.is_some() {
                                merged_90d += 1;
                            }
                            if seen_repos.insert(pr.target.repository.full_name()) {
                                active_repos.push(pr.target.repository.clone());
                            }
                        }
                    }
                    if let Ok(events) = events_res {
                        for event in &events.items {
                            if seen_repos.insert(event.repository.full_name()) {
                                active_repos.push(event.repository.clone());
                            }
                        }
                    }
                    let copilot_seat = seat_res.ok().flatten();
                    let copilot_usage = usage_res.ok().flatten();
                    data.user_overview = Some(super::org_user::UserOverviewMeta {
                        login: login.clone(),
                        avatar_url: profile.user.avatar_url.clone(),
                        org: client.account.organization().to_string(),
                        role,
                        commits_today,
                        open_prs,
                        merged_90d,
                        active_repos,
                        copilot_seat,
                        copilot_usage,
                    });
                }
                UserTab::Authored | UserTab::Reviewed => {
                    let result = client
                        .user_pull_requests(&login, tab == UserTab::Reviewed, force)
                        .await?;
                    let account = client.account.clone();
                    data.rows = result
                        .items
                        .into_iter()
                        .map(|pull| pull_row(account.clone(), pull))
                        .collect();
                    data.warnings = result
                        .warnings
                        .into_iter()
                        .map(|error| error.to_string())
                        .collect();
                    if result.truncated {
                        data.warnings.push(
                            "Search results are partial. Open GitHub for older requests.".into(),
                        );
                    }
                }
                UserTab::Teams => {
                    data.paged(client.user_teams(&login, after, force).await?, |team| {
                        let mut row = Row::text(team.name, team.description.unwrap_or_default());
                        row.route = Some(Route::Team(team.slug));
                        row.url = team.url;
                        row
                    })
                }
                UserTab::Activity => {
                    let page = client.user_events(&login, after, force).await?;
                    if after.is_none() {
                        cached = Some(CachedRoute::UserActivity { page: page.clone() });
                    }
                    data.paged(page, user_event_row);
                }
            }
        }
    }
    Ok((data, cached))
}

pub(super) fn format_language_percentages(
    languages: &std::collections::BTreeMap<String, u64>,
) -> String {
    let mut sorted: Vec<(&str, u64)> = languages
        .iter()
        .filter(|(_, bytes)| **bytes > 0)
        .map(|(name, bytes)| (name.as_str(), *bytes))
        .collect();
    if sorted.is_empty() {
        return "None reported".into();
    }
    sorted.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let total: u128 = sorted.iter().map(|(_, bytes)| u128::from(*bytes)).sum();
    if total == 0 {
        return "None reported".into();
    }
    sorted
        .into_iter()
        .map(|(name, bytes)| {
            let pct = (bytes as f64 / total as f64) * 100.0;
            format!("{name} {pct:.1}%")
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

pub(super) fn format_size_kb(size_kb: u64) -> String {
    if size_kb >= 1024 * 1024 {
        format!("{:.1} GB", size_kb as f64 / (1024.0 * 1024.0))
    } else if size_kb >= 1024 {
        format!("{:.1} MB", size_kb as f64 / 1024.0)
    } else {
        format!("{size_kb} KB")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_list_separates_the_title_from_its_remaining_message() {
        let repository = RepositoryRef::new("fixture-org", "native-demo").unwrap();
        for (message, expected_body) in [
            ("Improve native navigation", None),
            ("Improve native navigation\n\n", None),
            (
                "Improve native navigation\r\n\r\nKeep keyboard focus.\r\n\r\nPreserve navigation history.",
                Some("Keep keyboard focus.\n\nPreserve navigation history."),
            ),
        ] {
            let row = commit_row(Commit {
                repository: repository.clone(),
                sha: "a".repeat(40),
                message: message.into(),
                author: "fixture-author".into(),
                author_login: None,
                author_avatar_url: None,
                date: "2026-10-15T12:00:00Z".into(),
                url: Some("https://github.com/fixture-org/native-demo/commit/example".into()),
            });
            assert_eq!(row.author, None);
            assert_eq!(row.title, "Improve native navigation");
            assert_eq!(row.body.as_deref(), expected_body);
            assert_eq!(
                row.route,
                Some(Route::Commit(repository.clone(), "a".repeat(40)))
            );
            assert_eq!(
                row.url.as_deref(),
                Some("https://github.com/fixture-org/native-demo/commit/example")
            );
        }
    }

    #[test]
    fn language_percentages_sort_descending_and_handle_empty() {
        assert_eq!(
            format_language_percentages(&std::collections::BTreeMap::new()),
            "None reported"
        );
        let languages = std::collections::BTreeMap::from([
            ("TypeScript".into(), 100),
            ("Rust".into(), 600),
            ("Empty".into(), 0),
        ]);
        assert_eq!(
            format_language_percentages(&languages),
            "Rust 85.7% · TypeScript 14.3%"
        );
        assert_eq!(format_size_kb(128), "128 KB");
        assert_eq!(format_size_kb(2048), "2.0 MB");
    }
}
