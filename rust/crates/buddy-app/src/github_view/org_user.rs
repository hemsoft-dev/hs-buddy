//! Organization overview dashboard (metrics, top contributors, filterable/sortable
//! member roster with spotlight, configured accounts) and User detail dashboard
//! (hero, metric cards, active repositories, and Copilot seat / premium usage).
use buddy_core::github::{
    OrganizationInsights, RepositoryRef, UserCopilotSeat, UserCopilotUsage, UserSummary,
};
use gpui_kit::base::Selectable as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::input::Input;
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::{App, Context, IntoElement, ParentElement as _, Styled as _, div};

use super::GitHubView;
use super::controls::{initials_badge, pill_badge, short_date};
use super::data::{RepoTab, Route, UserTab};
use crate::settings::Settings;
use crate::zoom::zpx;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum RosterSort {
    #[default]
    NameAsc,
    NameDesc,
    FavoritesFirst,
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

pub(super) fn filter_and_sort_members<'a>(
    members: &'a [UserSummary],
    query: &str,
    sort: RosterSort,
    org: &str,
    favorite_users: &[String],
) -> Vec<&'a UserSummary> {
    let q = query.trim().to_lowercase();
    let mut list: Vec<&UserSummary> = members
        .iter()
        .filter(|m| {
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
        RosterSort::FavoritesFirst => {
            list.sort_by(|a, b| {
                let fa = buddy_core::github::is_favorite_user(favorite_users, org, &a.login);
                let fb = buddy_core::github::is_favorite_user(favorite_users, org, &b.login);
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
        let members_label = meta.insights.members.len().to_string();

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
                        .child(initials_badge(login, cx))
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

        // Member roster with filter, sort, and spotlight.
        if !meta.insights.members.is_empty() {
            let query = self.org_member_filter.read(cx).value().to_string();
            let favorites = &Settings::global(cx).config.ui.favorite_users;
            let visible = filter_and_sort_members(
                &meta.insights.members,
                &query,
                self.org_roster_sort,
                &org,
                favorites,
            );

            let mut controls = h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(zpx(13.0))
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .child(format!(
                            "Member Roster ({}/{})",
                            visible.len(),
                            meta.insights.members.len()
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
                        (RosterSort::FavoritesFirst, "Favorites"),
                    ]
                    .into_iter()
                    .enumerate()
                    .map(|(idx, (sort, label))| {
                        Button::new(format!("github-roster-sort-{idx}"))
                            .small()
                            .label(label)
                            .selected(self.org_roster_sort == sort)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.org_roster_sort = sort;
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
                        .child(initials_badge(&member.login, cx))
                        .child(div().text_size(zpx(12.0)).child(format!(
                            "Spotlight: {}",
                            member.name.as_deref().unwrap_or(&member.login)
                        )))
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
            for (idx, member) in visible.into_iter().take(40).enumerate() {
                let spotlight_login = member.login.clone();
                let is_spotlight = self
                    .org_spotlight_member
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&member.login));
                roster_chips = roster_chips.child(
                    Button::new(format!("github-roster-member-{idx}"))
                        .small()
                        .label(format!("@{}", member.login))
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
                );
            }

            section = section.child(
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(zpx(6.0))
                    .border_1()
                    .border_color(cx.theme().border)
                    .child(controls)
                    .child(roster_chips),
            );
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
                .child(initials_badge(&meta.login, cx))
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

    #[test]
    fn roster_filter_and_sort_support_search_alpha_and_favorites() {
        let members = vec![
            UserSummary {
                login: "charlie".into(),
                name: Some("Charlie Dev".into()),
                kind: "User".into(),
                url: None,
            },
            UserSummary {
                login: "alice".into(),
                name: Some("Alice Eng".into()),
                kind: "User".into(),
                url: None,
            },
            UserSummary {
                login: "bob".into(),
                name: None,
                kind: "User".into(),
                url: None,
            },
        ];
        let favs = vec!["TeamOrg/charlie".to_string()];

        let asc = filter_and_sort_members(&members, "", RosterSort::NameAsc, "TeamOrg", &favs);
        assert_eq!(
            asc.iter().map(|m| m.login.as_str()).collect::<Vec<_>>(),
            vec!["alice", "bob", "charlie"]
        );

        let fav_first =
            filter_and_sort_members(&members, "", RosterSort::FavoritesFirst, "TeamOrg", &favs);
        assert_eq!(
            fav_first
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["charlie", "alice", "bob"]
        );

        let filtered =
            filter_and_sort_members(&members, "eng", RosterSort::NameAsc, "TeamOrg", &favs);
        assert_eq!(
            filtered
                .iter()
                .map(|m| m.login.as_str())
                .collect::<Vec<_>>(),
            vec!["alice"]
        );
    }
}
