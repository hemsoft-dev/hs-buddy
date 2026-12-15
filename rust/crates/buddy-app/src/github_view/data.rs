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
    pub url: Option<String>,
    pub comment: Option<CommentRef>,
    pub thread: Option<ThreadRef>,
    pub resolved: bool,
    /// The PR a PR-list row can act on: approve, request reviews, copy its link.
    pub listed: Option<ListedPull>,
    /// The issue an issue-list row's menu acts on.
    pub issue: Option<ListedIssue>,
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
            url: None,
            comment: None,
            thread: None,
            resolved: false,
            listed: None,
            issue: None,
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
    let mut row = Row::text(
        format!("#{} {}", pull.target.number, pull.title),
        format!(
            "{} · {} · @{} · {} → {} · {}",
            pull.target.repository.full_name(),
            pull.state,
            pull.author,
            pull.head_branch,
            pull.base_branch,
            timestamp
        ),
    );
    row.account = Some(account.clone());
    row.author = Some(pull.author);
    row.url = Some(pull.target.web_url());
    row.listed = Some(ListedPull {
        account,
        target: pull.target.clone(),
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
            "{} · {} · {} comments · {}",
            issue.state,
            issue.author,
            issue.comment_count,
            issue.labels.join(", ")
        ),
    );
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
    row.route = Some(Route::Repository(repo.target, RepoTab::Overview));
    row
}
fn user_row(user: UserSummary) -> Row {
    let mut row = Row::text(user.login.clone(), user.name.unwrap_or(user.kind));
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
    row.body = Some(match comment.diff_hunk {
        Some(hunk) => format!("{hunk}\n\n{}", comment.body),
        None => comment.body,
    });
    row.url = comment.url;
    row.detail.push_str(
        &comment
            .reactions
            .iter()
            .filter(|(_, count)| *count > 0)
            .map(|(name, count)| format!(" · {name} {count}"))
            .collect::<String>(),
    );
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
            // The quota gauge and workbench are read on their own, so they
            // can never delay or fail the repository list.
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
                    data.description = summary.description;
                    data.warnings = detail.warnings;
                    data.rows.push(Row::text("Repository",format!("{} · branch {} · {} stars · {} forks · {} watchers · {} open issues · {} open PRs",summary.visibility,summary.default_branch.as_deref().unwrap_or("none"),summary.stars,summary.forks,summary.watchers.map(|n|n.to_string()).unwrap_or("unavailable".into()),detail.open_issues.map(|n|n.to_string()).unwrap_or("unavailable".into()),detail.open_prs.map(|n|n.to_string()).unwrap_or("unavailable".into()))));
                    data.rows.push(Row::text(
                        "Languages",
                        detail
                            .languages
                            .into_iter()
                            .map(|(name, bytes)| format!("{name}: {bytes} bytes"))
                            .collect::<Vec<_>>()
                            .join(" · "),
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
                    data.paged(
                        client
                            .repository_pull_requests(
                                &repo,
                                tab == RepoTab::ClosedPulls,
                                after,
                                force,
                            )
                            .await?,
                        |pull| pull_row(account.clone(), pull),
                    )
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
                PullTab::Conversation => data.paged(
                    client.pull_comments(&pull, after, force).await?,
                    comment_row,
                ),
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
                        row.body = Some(review.body);
                        row.url = review.url;
                        row
                    })
                }
                PullTab::Commits => {
                    data.paged(client.pull_commits(&pull, after, force).await?, commit_row)
                }
                PullTab::Files => {
                    data.paged(client.pull_files(&pull, after, force).await?, file_row)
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
                        row.body = Some(
                            thread
                                .comments
                                .items
                                .iter()
                                .map(|comment| format!("{}: {}", comment.author, comment.body))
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
                    for check in checks.checks {
                        let mut row = Row::text(
                            check.name,
                            format!(
                                "{} · {} · {}",
                                check.app.unwrap_or("Unknown provider".into()),
                                check.state,
                                check.conclusion.unwrap_or("pending".into())
                            ),
                        );
                        row.url = check.url;
                        data.rows.push(row);
                    }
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
            data.description = Some(format!(
                "{} · {} · {}\n\n{}",
                detail.issue.state,
                detail.issue.author,
                detail.issue.labels.join(", "),
                detail.body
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
            data.description = Some(format!(
                "{}\n{} · {} · +{} −{}\n\n{}",
                sha,
                detail.commit.author,
                detail.commit.date,
                detail.additions,
                detail.deletions,
                detail.commit.message
            ));
            data.paged(
                client.commit_files(&repo, &sha, after, force).await?,
                file_row,
            );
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
                    match client.user_contributions(&login, force).await {
                        Ok(calendar) => {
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
                    match client.user_org_role(&login, force).await {
                        Ok(Some(role)) => data.rows.push(Row::text("Organization role", role)),
                        Ok(None) => {}
                        Err(error) => data.warnings.push(error.to_string()),
                    }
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
                date: "2026-10-15T12:00:00Z".into(),
                url: Some("https://github.com/fixture-org/native-demo/commit/example".into()),
            });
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
}
