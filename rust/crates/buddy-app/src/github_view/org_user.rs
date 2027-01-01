//! Organization overview dashboard (metrics, top contributors, filterable/sortable
//! member roster with spotlight, configured accounts) and User detail dashboard
//! (hero, metric cards, active repositories, and Copilot seat / premium usage).
use std::collections::{BTreeMap, HashSet};

use buddy_core::github::{
    CommitActivityCoverage, OrganizationInsights, RepositoryRef, UserCopilotSeat, UserCopilotUsage,
    UserSummary,
};
use gpui_kit::base::{Disableable as _, Selectable as _};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{App, Context, IntoElement, ParentElement as _, Styled as _, div};

use super::GitHubView;
use super::controls::{pill_badge, short_date};
use super::data::{RepoTab, Route, UserTab};
use crate::settings::Settings;
use crate::zoom::zpx;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum RosterFilter {
    #[default]
    All,
    Active,
    Configured,
    Idle,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum RosterSort {
    #[default]
    NameAsc,
    NameDesc,
    Commits,
    FavoritesFirst,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct RosterCounts {
    pub all: usize,
    pub active: usize,
    pub configured: usize,
    pub idle: usize,
}

pub(super) fn roster_notices(insights: &OrganizationInsights) -> Vec<String> {
    let mut notices = Vec::new();
    match insights.commits_today_coverage {
        CommitActivityCoverage::Complete => {}
        CommitActivityCoverage::Partial { sampled, total } => {
            notices.push(format!(
                "Activity reflects {sampled} of {total} commits today; Active/Idle counts and Commits sort may be incomplete."
            ));
        }
        CommitActivityCoverage::Unavailable => {
            notices.push(
                "Today's commit activity is unavailable; Active/Idle filters and Commits sort require commit search data."
                    .to_string(),
            );
        }
    }
    if insights.members_truncated {
        notices.push(
            "Showing the first 500 organization members. Open GitHub for the complete directory."
                .to_string(),
        );
    }
    notices
}

pub(super) fn compute_roster_counts(
    members: &[UserSummary],
    commits_by_login: &BTreeMap<String, u64>,
    configured_logins: &HashSet<String>,
) -> RosterCounts {
    let all = members.len();
    let active = members
        .iter()
        .filter(|m| {
            commits_by_login
                .get(&m.login.to_ascii_lowercase())
                .copied()
                .unwrap_or(0)
                > 0
        })
        .count();
    let configured = members
        .iter()
        .filter(|m| configured_logins.contains(&m.login.to_ascii_lowercase()))
        .count();
    RosterCounts {
        all,
        active,
        configured,
        idle: all.saturating_sub(active),
    }
}

#[derive(Debug, Clone, Default)]
pub struct OrgOverviewMeta {
    pub repo_count: usize,
    pub stars: u64,
    pub insights: OrganizationInsights,
}

#[derive(Debug, Clone, Default)]
pub struct UserOverviewMeta {
    pub login: String,
    pub avatar_url: Option<String>,
    pub org: String,
    pub role: Option<String>,
    pub commits_today: u64,
    pub open_prs: usize,
    pub merged_90d: usize,
    pub active_repos: Vec<RepositoryRef>,
    pub copilot_seat: Option<UserCopilotSeat>,
    pub copilot_usage: Option<UserCopilotUsage>,
}

fn stat_card(label: &str, value: impl Into<String>, cx: &App) -> gpui_kit::Div {
    v_flex()
        .min_w(zpx(120.0))
        .px_3()
        .py_2()
        .gap(zpx(2.0))
        .rounded(zpx(6.0))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(
            div()
                .text_size(zpx(11.0))
                .text_color(cx.theme().muted_foreground)
                .child(label.to_string()),
        )
        .child(
            div()
                .text_size(zpx(14.0))
                .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                .child(value.into()),
        )
}

pub(super) struct RosterContext<'a> {
    pub org: &'a str,
    pub favorite_users: &'a [String],
    pub commits_by_login: &'a BTreeMap<String, u64>,
    pub configured_logins: &'a HashSet<String>,
}

pub(super) fn filter_and_sort_members<'a>(
    members: &'a [UserSummary],
    query: &str,
    filter: RosterFilter,
    sort: RosterSort,
    ctx: &RosterContext<'_>,
) -> Vec<&'a UserSummary> {
    let q = query.trim().to_lowercase();
    let commits_for = |login: &str| -> u64 {
        ctx.commits_by_login
            .get(&login.to_ascii_lowercase())
            .copied()
            .unwrap_or(0)
    };
    let mut list: Vec<&UserSummary> = members
        .iter()
        .filter(|m| {
            let status_ok = match filter {
                RosterFilter::All => true,
                RosterFilter::Active => commits_for(&m.login) > 0,
                RosterFilter::Configured => ctx
                    .configured_logins
                    .contains(&m.login.to_ascii_lowercase()),
                RosterFilter::Idle => commits_for(&m.login) == 0,
            };
            if !status_ok {
                return false;
            }
            q.is_empty()
                || m.login.to_lowercase().contains(&q)
                || m.name
                    .as_deref()
                    .is_some_and(|n| n.to_lowercase().contains(&q))
        })
        .collect();
    match sort {
        RosterSort::NameAsc => {
            list.sort_by(|a, b| {
                a.login
                    .to_ascii_lowercase()
                    .cmp(&b.login.to_ascii_lowercase())
            });
        }
        RosterSort::NameDesc => {
            list.sort_by(|a, b| {
                b.login
                    .to_ascii_lowercase()
                    .cmp(&a.login.to_ascii_lowercase())
            });
        }
        RosterSort::Commits => {
            list.sort_by(|a, b| {
                commits_for(&b.login)
                    .cmp(&commits_for(&a.login))
                    .then_with(|| {
                        a.login
                            .to_ascii_lowercase()
                            .cmp(&b.login.to_ascii_lowercase())
                    })
            });
        }
        RosterSort::FavoritesFirst => {
            list.sort_by(|a, b| {
                let fa =
                    buddy_core::github::is_favorite_user(ctx.favorite_users, ctx.org, &a.login);
                let fb =
                    buddy_core::github::is_favorite_user(ctx.favorite_users, ctx.org, &b.login);
                fb.cmp(&fa).then_with(|| {
                    a.login
                        .to_ascii_lowercase()
                        .cmp(&b.login.to_ascii_lowercase())
                })
            });
        }
    }
    list
}

impl GitHubView {
    /// Load supplementary organization insights (members, open PR count via
    /// GraphQL, commits today, top contributors) asynchronously without blocking
    /// the primary repository overview or consuming REST search quota.
    pub(super) fn load_org_insights(
        &mut self,
        repositories: Vec<buddy_core::github::RepositorySummary>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.active || self.route != Route::Organization {
            return;
        }
        let Some(account) = self.account.clone() else {
            return;
        };
        let client = self.clients.for_account(account.clone());
        let expected_account = account;
        let rx = crate::runtime::Runtime::global(cx)
            .spawn(async move { client.organization_insights(&repositories, force).await });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(insights)) = rx.await {
                let _ = this.update(cx, |this, cx| {
                    if this.route == Route::Organization
                        && this.account.as_ref() == Some(&expected_account)
                        && let Some(data) = &mut this.data
                        && let Some(meta) = &mut data.org_overview
                    {
                        meta.insights = insights;
                        this.prefetch_visible_avatars(cx);
                        cx.notify();
                    }
                });
            }
        })
        .detach();
    }

    /// Organization overview metrics, Open on GitHub, configured accounts,
    /// top contributors, and interactive member roster with spotlight.
    pub(super) fn render_org_overview(
        &self,
        meta: &OrgOverviewMeta,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let org = self
            .account
            .as_ref()
            .map(|a| a.organization().to_string())
            .unwrap_or_default();
        let org_url = format!("https://github.com/{org}");
        let commits_label = meta
            .insights
            .commits_today
            .map(|n| n.to_string())
            .unwrap_or_else(|| "—".into());
        let open_prs_label = meta
            .insights
            .open_prs_count
            .map(|n| n.to_string())
            .unwrap_or_else(|| "—".into());
        let members_label = if meta.insights.members_truncated {
            format!("{}+", meta.insights.members.len())
        } else {
            meta.insights.members.len().to_string()
        };

        let mut section = v_flex().gap_3().child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(stat_card("Repositories", meta.repo_count.to_string(), cx))
                .child(stat_card("Commits Today", commits_label, cx))
                .child(stat_card("Stars", meta.stars.to_string(), cx))
                .child(stat_card("Open PRs", open_prs_label, cx))
                .child(stat_card("Members", members_label, cx))
                .child(
                    Button::new("github-open-org")
                        .label("Open on GitHub")
                        .on_click(move |_, _, cx| cx.open_url(&org_url)),
                ),
        );

        // Configured accounts section for this organization.
        let org_accounts: Vec<&buddy_core::github::AccountScope> = self
            .configured_accounts
            .iter()
            .filter(|a| a.organization().eq_ignore_ascii_case(&org))
            .collect();
        let configured_logins: HashSet<String> = org_accounts
            .iter()
            .map(|a| a.username().to_ascii_lowercase())
            .collect();
        if !org_accounts.is_empty() {
            let mut acct_row = h_flex().flex_wrap().items_center().gap_2().child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child("Configured accounts:"),
            );
            for acct in org_accounts {
                let active = self.account.as_ref() == Some(acct);
                acct_row = acct_row.child(pill_badge(
                    format!("{} / {}", acct.organization(), acct.username()),
                    active,
                    cx,
                ));
            }
            section = section.child(acct_row);
        }

        // Top contributors strip.
        if !meta.insights.top_contributors.is_empty() {
            let mut top_row = h_flex().flex_wrap().items_center().gap_2();
            for (idx, (login, count)) in meta.insights.top_contributors.iter().enumerate() {
                let target_login = login.clone();
                top_row = top_row.child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(self.avatar_or_initials(login, None, 18.0, cx))
                        .child(
                            Button::new(format!("github-org-contrib-{idx}"))
                                .small()
                                .label(format!("@{login} ({count})"))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open(
                                        Route::User(target_login.clone(), UserTab::Overview),
                                        cx,
                                    );
                                })),
                        ),
                );
            }
            section = section.child(
                v_flex()
                    .gap_1()
                    .p_3()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .text_size(zpx(13.0))
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .child("Top Contributors"),
                    )
                    .child(top_row),
            );
        }

        // Member roster with status filters, search, sort, and spotlight (no silent truncation).
        if !meta.insights.members.is_empty() {
            let query = self.org_member_filter.read(cx).value().to_string();
            let favorites = &Settings::global(cx).config.ui.favorite_users;
            let counts = compute_roster_counts(
                &meta.insights.members,
                &meta.insights.commits_today_by_login,
                &configured_logins,
            );
            let roster_ctx = RosterContext {
                org: &org,
                favorite_users: favorites,
                commits_by_login: &meta.insights.commits_today_by_login,
                configured_logins: &configured_logins,
            };
            let coverage = meta.insights.commits_today_coverage;
            let activity_unavailable = coverage == CommitActivityCoverage::Unavailable;
            let effective_filter = if activity_unavailable
                && matches!(
                    self.org_roster_filter,
                    RosterFilter::Active | RosterFilter::Idle
                ) {
                RosterFilter::All
            } else {
                self.org_roster_filter
            };
            let effective_sort =
                if activity_unavailable && self.org_roster_sort == RosterSort::Commits {
                    RosterSort::NameAsc
                } else {
                    self.org_roster_sort
                };
            let visible = filter_and_sort_members(
                &meta.insights.members,
                &query,
                effective_filter,
                effective_sort,
                &roster_ctx,
            );

            let total_suffix = if meta.insights.members_truncated {
                "+"
            } else {
                ""
            };
            let mut controls = h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(zpx(13.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(format!(
                            "Member Roster ({} of {}{})",
                            visible.len(),
                            meta.insights.members.len(),
                            total_suffix
                        )),
                )
                .child(
                    div()
                        .w(zpx(180.0))
                        .child(Input::new(&self.org_member_filter)),
                )
                .children(
                    [
                        (RosterSort::NameAsc, "A–Z"),
                        (RosterSort::NameDesc, "Z–A"),
                        (RosterSort::Commits, "Commits"),
                        (RosterSort::FavoritesFirst, "Favorites"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (sort, label))| {
                        let disabled = activity_unavailable && sort == RosterSort::Commits;
                        Button::new(format!("github-roster-sort-{idx}"))
                            .small()
                            .label(label)
                            .disabled(disabled)
                            .selected(effective_sort == sort)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.org_roster_sort = sort;
                                cx.notify();
                            }))
                    }),
                );

            let (active_label, idle_label) = match coverage {
                CommitActivityCoverage::Complete => (
                    format!("Active ({})", counts.active),
                    format!("Idle ({})", counts.idle),
                ),
                CommitActivityCoverage::Partial { .. } => (
                    format!("Active ({}+)", counts.active),
                    format!("Idle (≤{})", counts.idle),
                ),
                CommitActivityCoverage::Unavailable => {
                    ("Active (—)".to_string(), "Idle (—)".to_string())
                }
            };
            let filter_bar = h_flex().flex_wrap().items_center().gap_1().children(
                [
                    (RosterFilter::All, format!("All ({})", counts.all), false),
                    (RosterFilter::Active, active_label, activity_unavailable),
                    (
                        RosterFilter::Configured,
                        format!("Configured ({})", counts.configured),
                        false,
                    ),
                    (RosterFilter::Idle, idle_label, activity_unavailable),
                ]
                .into_iter()
                .enumerate()
                .map(|(idx, (filter, label, disabled))| {
                    Button::new(format!("github-roster-filter-{idx}"))
                        .small()
                        .label(label)
                        .disabled(disabled)
                        .selected(effective_filter == filter)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.org_roster_filter = filter;
                            cx.notify();
                        }))
                }),
            );

            let spotlight_member = self
                .org_spotlight_member
                .as_deref()
                .and_then(|login| {
                    meta.insights
                        .members
                        .iter()
                        .find(|m| m.login.eq_ignore_ascii_case(login))
                })
                .or_else(|| visible.first().copied());

            if let Some(member) = spotlight_member {
                let open_login = member.login.clone();
                let member_commits = meta
                    .insights
                    .commits_today_by_login
                    .get(&member.login.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(0);
                let spotlight_label = if member_commits > 0 {
                    format!(
                        "Spotlight: {} · {} today",
                        member.name.as_deref().unwrap_or(&member.login),
                        member_commits
                    )
                } else {
                    format!(
                        "Spotlight: {}",
                        member.name.as_deref().unwrap_or(&member.login)
                    )
                };
                controls = controls.child(
                    h_flex()
                        .items_center()
                        .gap_2()
                        .px_2()
                        .py(zpx(2.0))
                        .rounded(zpx(6.0))
                        .bg(cx.theme().secondary)
                        .border_1()
                        .border_color(cx.theme().border)
                        .child(self.avatar_or_initials(
                            &member.login,
                            member.avatar_url.as_deref(),
                            20.0,
                            cx,
                        ))
                        .child(div().text_size(zpx(12.0)).child(spotlight_label))
                        .child(
                            Button::new("github-roster-spotlight-open")
                                .small()
                                .label("Open profile")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.open(
                                        Route::User(open_login.clone(), UserTab::Overview),
                                        cx,
                                    );
                                })),
                        ),
                );
            }

            let mut roster_chips = h_flex().flex_wrap().gap_1();
            let visible_empty = visible.is_empty();
            for (idx, member) in visible.into_iter().enumerate() {
                let spotlight_login = member.login.clone();
                let is_spotlight = self
                    .org_spotlight_member
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&member.login));
                let commits = meta
                    .insights
                    .commits_today_by_login
                    .get(&member.login.to_ascii_lowercase())
                    .copied()
                    .unwrap_or(0);
                let is_configured = configured_logins.contains(&member.login.to_ascii_lowercase());
                let chip_label = match (commits > 0, is_configured) {
                    (true, true) => format!("@{} · {} today · configured", member.login, commits),
                    (true, false) => format!("@{} · {} today", member.login, commits),
                    (false, true) => format!("@{} · configured", member.login),
                    (false, false) => format!("@{}", member.login),
                };
                roster_chips = roster_chips.child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .child(self.avatar_or_initials(
                            &member.login,
                            member.avatar_url.as_deref(),
                            18.0,
                            cx,
                        ))
                        .child(
                            Button::new(format!("github-roster-member-{idx}"))
                                .small()
                                .label(chip_label)
                                .selected(is_spotlight)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this
                                        .org_spotlight_member
                                        .as_deref()
                                        .is_some_and(|s| s.eq_ignore_ascii_case(&spotlight_login))
                                    {
                                        this.open(
                                            Route::User(spotlight_login.clone(), UserTab::Overview),
                                            cx,
                                        );
                                    } else {
                                        this.org_spotlight_member = Some(spotlight_login.clone());
                                        cx.notify();
                                    }
                                })),
                        ),
                );
            }

            let mut roster_card = v_flex()
                .gap_2()
                .p_3()
                .rounded(zpx(6.0))
                .border_1()
                .border_color(cx.theme().border)
                .child(controls)
                .child(filter_bar);
            for notice in roster_notices(&meta.insights) {
                roster_card = roster_card.child(
                    div()
                        .text_size(zpx(11.0))
                        .text_color(cx.theme().muted_foreground)
                        .child(notice),
                );
            }
            if visible_empty {
                roster_card = roster_card.child(
                    div()
                        .text_size(zpx(12.0))
                        .text_color(cx.theme().muted_foreground)
                        .child("No members match the current filter."),
                );
            } else {
                roster_card = roster_card.child(roster_chips);
            }
            section = section.child(roster_card);
        }

        section
    }

    /// Compact User detail metric cards, Back to Org link, and active repositories
    /// rendered above the contribution calendar.
    pub(super) fn render_user_overview_top(
        &self,
        meta: &UserOverviewMeta,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let mut section = v_flex().gap_2().child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(self.avatar_or_initials(&meta.login, meta.avatar_url.as_deref(), 32.0, cx))
                .children(
                    meta.role
                        .as_deref()
                        .map(|role| pill_badge(format!("Role: {role}"), false, cx)),
                )
                .child(
                    Button::new("github-user-back-org")
                        .small()
                        .label(format!("← {} Overview", meta.org))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.open(Route::Organization, cx);
                        })),
                ),
        );

        section = section.child(
            h_flex()
                .flex_wrap()
                .gap_2()
                .child(stat_card(
                    "Commits Today",
                    meta.commits_today.to_string(),
                    cx,
                ))
                .child(stat_card("Open PRs", meta.open_prs.to_string(), cx))
                .child(stat_card("Merged 90d", meta.merged_90d.to_string(), cx))
                .child(stat_card(
                    "Active Repos",
                    meta.active_repos.len().to_string(),
                    cx,
                )),
        );

        if !meta.active_repos.is_empty() {
            let mut repos_row = h_flex().flex_wrap().items_center().gap_1().child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child("Active repositories:"),
            );
            for (idx, repo) in meta.active_repos.iter().take(12).enumerate() {
                let target = repo.clone();
                repos_row = repos_row.child(
                    Button::new(format!("github-user-active-repo-{idx}"))
                        .small()
                        .label(repo.full_name())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open(Route::Repository(target.clone(), RepoTab::Overview), cx);
                        })),
                );
            }
            section = section.child(repos_row);
        }

        section
    }

    /// Copilot seat & premium request usage section for `Route::User(_, UserTab::Overview)`,
    /// rendered below the contribution calendar.
    pub(super) fn render_user_copilot_section(
        &self,
        meta: &UserOverviewMeta,
        cx: &App,
    ) -> impl IntoElement + use<> {
        let mut card = v_flex()
            .gap_2()
            .p_3()
            .rounded(zpx(6.0))
            .border_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_size(zpx(13.0))
                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                    .child("Copilot Seat & Premium Usage"),
            );

        if let Some(seat) = &meta.copilot_seat {
            let mut parts = Vec::new();
            if let Some(plan) = &seat.plan_type {
                parts.push(format!("Plan: {plan}"));
            }
            if let Some(last) = &seat.last_activity_at {
                parts.push(format!("Last activity: {}", short_date(last)));
            }
            if let Some(editor) = &seat.last_activity_editor {
                parts.push(format!("Editor: {editor}"));
            }
            if let Some(cancel) = &seat.pending_cancellation_date {
                parts.push(format!("Pending cancellation: {}", short_date(cancel)));
            }
            card = card.child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .child(pill_badge("Seat assigned", true, cx))
                    .child(
                        div()
                            .text_size(zpx(12.0))
                            .text_color(cx.theme().muted_foreground)
                            .child(parts.join(" · ")),
                    ),
            );
        } else {
            card = card.child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child("Copilot seat status unavailable for this account or member."),
            );
        }

        if let Some(usage) = &meta.copilot_usage {
            let mut stats = h_flex().flex_wrap().gap_2();
            if usage.unlimited {
                stats = stats.child(pill_badge("Quota: Unlimited", true, cx));
            } else if let (Some(rem), Some(ent)) = (usage.remaining, usage.entitlement) {
                let pct = usage
                    .percent_remaining
                    .map(|p| format!(" ({p:.0}% left)"))
                    .unwrap_or_default();
                stats = stats.child(pill_badge(
                    format!("Remaining: {rem}/{ent}{pct}"),
                    false,
                    cx,
                ));
            }
            if let Some(reqs) = usage.premium_requests {
                stats = stats.child(pill_badge(
                    format!("Premium requests: {reqs:.0}"),
                    false,
                    cx,
                ));
            }
            if let Some(net) = usage.net_amount {
                let gross = usage.gross_amount.unwrap_or(0.0);
                let discount = usage.discount_amount.unwrap_or(0.0);
                stats = stats.child(pill_badge(
                    format!("Gross ${gross:.2} · Discount ${discount:.2} · Net ${net:.2}"),
                    false,
                    cx,
                ));
            }
            if let Some(reset) = &usage.quota_reset_date {
                stats = stats.child(pill_badge(
                    format!("Resets {}", short_date(reset)),
                    false,
                    cx,
                ));
            }
            card = card.child(stats);
            if !usage.top_models.is_empty() {
                let models_text = usage
                    .top_models
                    .iter()
                    .map(|m| format!("{}: {:.0} (${:.2})", m.model, m.quantity, m.net_amount))
                    .collect::<Vec<_>>()
                    .join(" · ");
                card = card.child(
                    div()
                        .text_size(zpx(12.0))
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Top models: {models_text}")),
                );
            }
        } else {
            card = card.child(
                div()
                    .text_size(zpx(12.0))
                    .text_color(cx.theme().muted_foreground)
                    .child(
                        "Premium request usage unavailable (configure Enterprise Slug in Settings for member billing).",
                    ),
            );
        }
        card
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn member(login: &str, name: Option<&str>) -> UserSummary {
        UserSummary {
            login: login.into(),
            name: name.map(Into::into),
            kind: "User".into(),
            url: None,
            avatar_url: None,
        }
    }

    #[test]
    fn roster_filter_and_sort_support_search_status_commits_and_favorites() {
        let members = vec![
            member("charlie", Some("Charlie Dev")),
            member("alice", Some("Alice Eng")),
            member("bob", None),
            member("dana", Some("Dana Ops")),
        ];
        let favs = vec!["TeamOrg/charlie".to_string()];
        let mut commits = BTreeMap::new();
        commits.insert("bob".into(), 5);
        commits.insert("alice".into(), 2);
        let configured: HashSet<String> = ["alice".into(), "dana".into()].into_iter().collect();

        let counts = compute_roster_counts(&members, &commits, &configured);
        assert_eq!(
            counts,
            RosterCounts {
                all: 4,
                active: 2,
                configured: 2,
                idle: 2,
            }
        );

        let roster_ctx = RosterContext {
            org: "TeamOrg",
            favorite_users: &favs,
            commits_by_login: &commits,
            configured_logins: &configured,
        };

        let asc = filter_and_sort_members(
            &members,
            "",
            RosterFilter::All,
            RosterSort::NameAsc,
            &roster_ctx,
        );
        assert_eq!(
            asc.iter().map(|m| m.login.as_str()).collect::<Vec<_>>(),
            vec!["alice", "bob", "charlie", "dana"]
        );

        let by_commits = filter_and_sort_members(
            &members,
            "",
            RosterFilter::All,
            RosterSort::Commits,
            &roster_ctx,
        );
        assert_eq!(
            by_commits
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["bob", "alice", "charlie", "dana"]
        );

        let active_only = filter_and_sort_members(
            &members,
            "",
            RosterFilter::Active,
            RosterSort::Commits,
            &roster_ctx,
        );
        assert_eq!(
            active_only
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["bob", "alice"]
        );

        let configured_only = filter_and_sort_members(
            &members,
            "",
            RosterFilter::Configured,
            RosterSort::NameAsc,
            &roster_ctx,
        );
        assert_eq!(
            configured_only
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["alice", "dana"]
        );

        let idle_only = filter_and_sort_members(
            &members,
            "",
            RosterFilter::Idle,
            RosterSort::NameAsc,
            &roster_ctx,
        );
        assert_eq!(
            idle_only
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["charlie", "dana"]
        );

        let fav_first = filter_and_sort_members(
            &members,
            "",
            RosterFilter::All,
            RosterSort::FavoritesFirst,
            &roster_ctx,
        );
        assert_eq!(
            fav_first
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["charlie", "alice", "bob", "dana"]
        );

        let filtered = filter_and_sort_members(
            &members,
            "eng",
            RosterFilter::All,
            RosterSort::NameAsc,
            &roster_ctx,
        );
        assert_eq!(
            filtered
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["alice"]
        );
    }

    #[gpui_kit::test]
    fn org_roster_renders_more_than_40_members_and_switches_status_filters_and_commit_sort(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::{TestQueryExt as _, TestWindowExt as _};

        let mut members: Vec<UserSummary> = (1..=55)
            .map(|i| member(&format!("member-{i:02}"), Some(&format!("Member {i:02}"))))
            .collect();
        members.push(member("First", Some("Configured Primary")));
        let mut commits = BTreeMap::new();
        commits.insert("member-55".into(), 9);
        commits.insert("first".into(), 4);
        commits.insert("member-42".into(), 2);

        let (handle, view) = cx
            .foreground_executor()
            .clone()
            .block_test(cx.update(|cx| {
                super::super::tests::setup(cx);
                gpui_kit::open_window(Default::default(), cx, move |window, cx| {
                    cx.new(|cx| {
                        let mut view = GitHubView::new(window, cx);
                        view.change_account(Some(super::super::tests::account("First")), cx);
                        view.route = Route::Organization;
                        view.data = Some(super::super::data::PageData {
                            title: "team".into(),
                            org_overview: Some(OrgOverviewMeta {
                                repo_count: 3,
                                stars: 12,
                                insights: OrganizationInsights {
                                    members,
                                    members_truncated: false,
                                    open_prs_count: Some(2),
                                    commits_today: Some(15),
                                    commits_today_by_login: commits,
                                    commits_today_coverage: CommitActivityCoverage::Complete,
                                    top_contributors: vec![("member-55".into(), 9)],
                                },
                            }),
                            ..Default::default()
                        });
                        view
                    })
                })
            }))
            .unwrap();

        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            // All 56 members render without truncating at 40.
            assert!(window.try_find("github-roster-member-0").is_some());
            assert!(window.try_find("github-roster-member-40").is_some());
            assert!(window.try_find("github-roster-member-55").is_some());

            // Click Active filter (`github-roster-filter-1`): exactly 3 active members remain.
            window.click("github-roster-filter-1", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).org_roster_filter, RosterFilter::Active);
            assert!(window.try_find("github-roster-member-0").is_some());
            assert!(window.try_find("github-roster-member-2").is_some());
            assert!(window.try_find("github-roster-member-3").is_none());

            // Click Configured filter (`github-roster-filter-2`): only `First` matches.
            window.click("github-roster-filter-2", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).org_roster_filter, RosterFilter::Configured);
            assert!(window.try_find("github-roster-member-0").is_some());
            assert!(window.try_find("github-roster-member-1").is_none());

            // Click Idle filter (`github-roster-filter-3`): 53 idle members remain (past 40!).
            window.click("github-roster-filter-3", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).org_roster_filter, RosterFilter::Idle);
            assert!(window.try_find("github-roster-member-52").is_some());
            assert!(window.try_find("github-roster-member-53").is_none());

            // Switch back to All (`github-roster-filter-0`) and sort by Commits (`github-roster-sort-2`).
            window.click("github-roster-filter-0", cx);
            window.click("github-roster-sort-2", cx);
            window.render_frame(cx);
            assert_eq!(view.read(cx).org_roster_filter, RosterFilter::All);
            assert_eq!(view.read(cx).org_roster_sort, RosterSort::Commits);
            assert!(window.try_find("github-roster-member-55").is_some());
            assert!(!window.find_all_by_label("Active (3)").is_empty());
            assert!(!window.find_all_by_label("Idle (53)").is_empty());

            // Partial commit coverage and >500 member truncation update labels and emit notices.
            view.update(cx, |this, cx| {
                let meta = this.data.as_mut().unwrap().org_overview.as_mut().unwrap();
                meta.insights.commits_today_coverage = CommitActivityCoverage::Partial {
                    sampled: 1000,
                    total: 1250,
                };
                meta.insights.members_truncated = true;
                let notices = roster_notices(&meta.insights);
                assert_eq!(notices.len(), 2);
                assert!(notices[0].contains("1000 of 1250"));
                assert!(notices[1].contains("first 500"));
                cx.notify();
            });
            window.render_frame(cx);
            assert!(!window.find_all_by_label("Active (3+)").is_empty());
            assert!(!window.find_all_by_label("Idle (≤53)").is_empty());

            // Unavailable commit coverage marks Active/Idle unknown, disables them, and falls back
            // to All instead of mislabeling every member as Idle.
            view.update(cx, |this, cx| {
                let meta = this.data.as_mut().unwrap().org_overview.as_mut().unwrap();
                meta.insights.commits_today = None;
                meta.insights.commits_today_by_login.clear();
                meta.insights.commits_today_coverage = CommitActivityCoverage::Unavailable;
                meta.insights.members_truncated = false;
                let notices = roster_notices(&meta.insights);
                assert_eq!(notices.len(), 1);
                assert!(notices[0].contains("unavailable"));
                this.org_roster_filter = RosterFilter::Active;
                cx.notify();
            });
            window.render_frame(cx);
            assert!(!window.find_all_by_label("Active (—)").is_empty());
            assert!(!window.find_all_by_label("Idle (—)").is_empty());
            assert!(window.try_find("github-roster-member-55").is_some());
        })
        .unwrap();
    }
}
