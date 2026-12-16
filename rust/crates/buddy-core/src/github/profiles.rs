use jiff::ToSpan;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::browsing::{deserialize_optional_web_url, number, valid_login};
use super::details::web_url;
use super::pulls::text;
use super::{
    ApiRequest, GitHubClient, GitHubError, Page, PageCursor, PullSearchResult, RepositoryRef,
    TeamSummary, UserSummary,
};

#[derive(Debug, Clone)]
pub struct UserProfile {
    pub user: UserSummary,
    pub bio: Option<String>,
    pub company: Option<String>,
    pub location: Option<String>,
    pub email: Option<String>,
    pub created_at: String,
    pub public_repositories: u64,
    pub followers: u64,
    pub following: u64,
}

#[derive(Debug, Clone)]
pub struct ContributionDay {
    pub date: String,
    pub count: u64,
    pub color: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UserContributions {
    pub total: u64,
    pub days: Vec<ContributionDay>,
    pub status_message: Option<String>,
    pub status_emoji: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserCopilotSeat {
    pub login: String,
    pub plan_type: Option<String>,
    pub created_at: Option<String>,
    pub last_activity_at: Option<String>,
    pub last_activity_editor: Option<String>,
    pub pending_cancellation_date: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CopilotModelUsage {
    pub model: String,
    pub quantity: f64,
    pub net_amount: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct UserCopilotUsage {
    pub plan: Option<String>,
    pub quota_reset_date: Option<String>,
    pub entitlement: Option<i64>,
    pub remaining: Option<i64>,
    pub percent_remaining: Option<f64>,
    pub unlimited: bool,
    pub premium_requests: Option<f64>,
    pub gross_amount: Option<f64>,
    pub discount_amount: Option<f64>,
    pub net_amount: Option<f64>,
    pub top_models: Vec<CopilotModelUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserEvent {
    pub id: String,
    pub kind: String,
    pub action: Option<String>,
    pub repository: RepositoryRef,
    pub created_at: String,
    pub title: String,
    #[serde(default, deserialize_with = "deserialize_optional_web_url")]
    pub url: Option<String>,
}

impl GitHubClient {
    pub async fn user_profile(&self, login: &str, force: bool) -> Result<UserProfile, GitHubError> {
        valid_login(login)?;
        let response = self
            .request(
                ApiRequest::get(format!("/users/{}", crate::http::encode_component(login))),
                force,
            )
            .await?
            .value;
        let value = &response.body;
        let user = UserSummary::parse(value)?;
        if !user.login.eq_ignore_ascii_case(login) {
            return Err(GitHubError::InvalidData);
        }
        Ok(UserProfile {
            user,
            bio: value["bio"].as_str().map(Into::into),
            company: value["company"].as_str().map(Into::into),
            location: value["location"].as_str().map(Into::into),
            email: value["email"].as_str().map(Into::into),
            created_at: text(value, "created_at")?.into(),
            public_repositories: number(value, "public_repos")?,
            followers: number(value, "followers")?,
            following: number(value, "following")?,
        })
    }

    pub async fn user_contributions(
        &self,
        login: &str,
        force: bool,
    ) -> Result<UserContributions, GitHubError> {
        valid_login(login)?;
        let query = "query NativeUserContributions($login:String!) {user(login:$login) {status {message emoji} contributionsCollection {contributionCalendar {totalContributions weeks {contributionDays {date contributionCount color}}}}}}";
        let response = self
            .request(
                ApiRequest::graphql(query, json!({"login":login}), false),
                force,
            )
            .await?
            .value;
        let user = &response.body["data"]["user"];
        if user.is_null() {
            return Err(GitHubError::NotFound);
        }
        let calendar = &user["contributionsCollection"]["contributionCalendar"];
        let weeks = calendar["weeks"]
            .as_array()
            .ok_or(GitHubError::InvalidData)?;
        let mut days = Vec::new();
        for week in weeks {
            for day in week["contributionDays"]
                .as_array()
                .ok_or(GitHubError::InvalidData)?
            {
                let date = text(day, "date")?;
                crate::wire_time::date(date).ok_or(GitHubError::InvalidData)?;
                days.push(ContributionDay {
                    date: date.into(),
                    count: number(day, "contributionCount")?,
                    color: day["color"].as_str().map(Into::into),
                });
            }
        }
        Ok(UserContributions {
            total: number(calendar, "totalContributions")?,
            days,
            status_message: user["status"]["message"].as_str().map(Into::into),
            status_emoji: user["status"]["emoji"].as_str().map(Into::into),
        })
    }

    pub async fn user_teams(
        &self,
        login: &str,
        cursor: Option<&PageCursor>,
        force: bool,
    ) -> Result<Page<TeamSummary>, GitHubError> {
        valid_login(login)?;
        if self.namespace_is_personal(force).await? {
            return Ok(Page {
                items: Vec::new(),
                next: None,
                truncated: false,
            });
        }
        let query = "query NativeUserTeams($org:String!,$login:String!,$after:String) {organization(login:$org) {teams(first:100,userLogins:[$login],after:$after) {pageInfo {hasNextPage endCursor} nodes {slug name description url}}}}";
        self.connection(
            query,
            json!({"org":self.account.organization(),"login":login}),
            "/data/organization/teams",
            cursor,
            force,
        )
        .await?
        .map(|value| {
            Ok(TeamSummary {
                slug: text(&value, "slug")?.into(),
                name: text(&value, "name")?.into(),
                description: value["description"].as_str().map(Into::into),
                members: None,
                repositories: None,
                url: web_url(&value["url"]),
            })
        })
    }

    pub async fn user_org_role(
        &self,
        login: &str,
        force: bool,
    ) -> Result<Option<String>, GitHubError> {
        valid_login(login)?;
        if self.namespace_is_personal(force).await? {
            return Ok(None);
        }
        let response = self
            .request(
                ApiRequest::get(format!(
                    "/orgs/{}/memberships/{}",
                    self.account.organization(),
                    crate::http::encode_component(login)
                )),
                force,
            )
            .await?
            .value;
        Ok(Some(text(&response.body, "role")?.into()))
    }

    pub async fn user_pull_requests(
        &self,
        login: &str,
        reviewed: bool,
        force: bool,
    ) -> Result<PullSearchResult, GitHubError> {
        valid_login(login)?;
        let namespace = if self.namespace_is_personal(force).await? {
            "user"
        } else {
            "org"
        };
        let date = jiff::tz::Offset::UTC
            .to_datetime(jiff::Timestamp::now())
            .date()
            .checked_sub(90.days())
            .map_err(|_| GitHubError::InvalidData)?;
        let scope = format!("{namespace}:{}", self.account.organization());
        // Match the incumbent profile: all open authored PRs, plus recent
        // merges. Reviewed PRs exclude the user's own PRs without a date cut.
        let queries = if reviewed {
            vec![format!(
                "is:pr reviewed-by:{login} -author:{login} {scope} sort:updated-desc"
            )]
        } else {
            vec![
                format!("is:pr author:{login} is:open {scope} sort:updated-desc"),
                format!("is:pr author:{login} is:merged merged:>={date} {scope} sort:updated-desc"),
            ]
        };
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut truncated = false;
        let mut warnings = Vec::new();
        let mut failures = Vec::new();
        for query in &queries {
            match self.search_pulls(query, force).await {
                Ok((found, limited)) => {
                    truncated |= limited;
                    items.extend(
                        found
                            .into_iter()
                            .filter(|pull| seen.insert(pull.target.key())),
                    );
                }
                Err(error) => failures.push(error),
            }
        }
        if failures.len() == queries.len() {
            return Err(failures.remove(0));
        }
        warnings.extend(failures);
        items.sort_by(|left, right| {
            right
                .updated_at
                .cmp(&left.updated_at)
                .then_with(|| left.target.key().cmp(&right.target.key()))
        });
        Ok(PullSearchResult {
            items,
            truncated,
            warnings,
        })
    }

    pub async fn user_events(
        &self,
        login: &str,
        cursor: Option<&PageCursor>,
        force: bool,
    ) -> Result<Page<UserEvent>, GitHubError> {
        valid_login(login)?;
        let page = self
            .rest_page(
                &format!("/users/{}/events", crate::http::encode_component(login)),
                cursor,
                None,
                force,
            )
            .await?;
        let mut items = Vec::new();
        for value in page.items {
            let repository = RepositoryRef::parse(text(&value["repo"], "name")?)?;
            if !repository
                .owner()
                .eq_ignore_ascii_case(self.account.organization())
            {
                continue;
            }
            let payload = &value["payload"];
            let url = web_url(&payload["pull_request"]["html_url"])
                .or_else(|| web_url(&payload["issue"]["html_url"]))
                .or_else(|| Some(repository.web_url()));
            let title = payload["pull_request"]["title"]
                .as_str()
                .or_else(|| payload["issue"]["title"].as_str())
                .or_else(|| payload["ref"].as_str())
                .unwrap_or("")
                .to_string();
            items.push(UserEvent {
                id: text(&value, "id")?.into(),
                kind: text(&value, "type")?.into(),
                action: payload["action"].as_str().map(Into::into),
                repository,
                created_at: text(&value, "created_at")?.into(),
                title,
                url,
            });
        }
        Ok(Page {
            items,
            next: page.next,
            truncated: page.truncated,
        })
    }

    /// Read a member's Copilot seat assignment for the selected organization.
    /// Returns `Ok(None)` when the account lacks admin scope or the user has no seat.
    pub async fn user_copilot_seat(
        &self,
        login: &str,
        force: bool,
    ) -> Result<Option<UserCopilotSeat>, GitHubError> {
        valid_login(login)?;
        if self.namespace_is_personal(force).await? {
            return Ok(None);
        }
        let path = format!(
            "/orgs/{}/members/{}/copilot",
            self.account.organization(),
            crate::http::encode_component(login)
        );
        match self.request_optional(ApiRequest::get(path), force).await {
            Ok(loaded) => {
                let value = &loaded.value.body;
                Ok(Some(UserCopilotSeat {
                    login: value["assignee"]["login"]
                        .as_str()
                        .unwrap_or(login)
                        .to_string(),
                    plan_type: value["plan_type"].as_str().map(Into::into),
                    created_at: value["created_at"].as_str().map(Into::into),
                    last_activity_at: value["last_activity_at"].as_str().map(Into::into),
                    last_activity_editor: value["last_activity_editor"].as_str().map(Into::into),
                    pending_cancellation_date: value["pending_cancellation_date"]
                        .as_str()
                        .map(Into::into),
                }))
            }
            Err(GitHubError::NotFound | GitHubError::Denied) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Read Copilot premium request usage for `login` through the selected account's
    /// scoped transport: `/copilot_internal/user` for self, or enterprise billing
    /// `/enterprises/{slug}/settings/billing/premium_request/usage?user={login}`
    /// when a valid `enterprise_slug` is configured. Never invokes external CLIs.
    pub async fn user_copilot_premium_usage(
        &self,
        login: &str,
        enterprise_slug: Option<&str>,
        force: bool,
    ) -> Result<Option<UserCopilotUsage>, GitHubError> {
        valid_login(login)?;
        if login.eq_ignore_ascii_case(self.account.username()) {
            match self
                .request_optional(ApiRequest::get("/copilot_internal/user"), force)
                .await
            {
                Ok(loaded) => {
                    let body = &loaded.value.body;
                    let premium = &body["quota_snapshots"]["premium_interactions"];
                    let entitlement = premium["entitlement"].as_i64();
                    let remaining = premium["remaining"].as_i64();
                    let used = match (entitlement, remaining) {
                        (Some(e), Some(r)) => Some((e - r).max(0) as f64),
                        _ => None,
                    };
                    return Ok(Some(UserCopilotUsage {
                        plan: body["copilot_plan"].as_str().map(Into::into),
                        quota_reset_date: body["quota_reset_date"].as_str().map(Into::into),
                        entitlement,
                        remaining,
                        percent_remaining: premium["percent_remaining"].as_f64(),
                        unlimited: premium["unlimited"].as_bool().unwrap_or(false),
                        premium_requests: used,
                        gross_amount: None,
                        discount_amount: None,
                        net_amount: None,
                        top_models: Vec::new(),
                    }));
                }
                Err(GitHubError::NotFound | GitHubError::Denied) => {}
                Err(error) => return Err(error),
            }
        }
        let Some(slug) = enterprise_slug
            .map(str::trim)
            .filter(|slug| !slug.is_empty() && crate::gh::is_valid_slug(slug))
        else {
            return Ok(None);
        };
        let now = jiff::tz::Offset::UTC
            .to_datetime(jiff::Timestamp::now())
            .date();
        let path = format!(
            "/enterprises/{slug}/settings/billing/premium_request/usage?year={}&month={}&user={}&product=Copilot",
            now.year(),
            now.month(),
            crate::http::encode_component(login)
        );
        match self.request_optional(ApiRequest::get(path), force).await {
            Ok(loaded) => {
                let items = loaded.value.body["usageItems"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let mut total_qty = 0.0f64;
                let mut total_gross = 0.0f64;
                let mut total_discount = 0.0f64;
                let mut total_net = 0.0f64;
                let mut by_model: std::collections::BTreeMap<String, (f64, f64)> =
                    std::collections::BTreeMap::new();
                for item in items {
                    let qty = item["grossQuantity"].as_f64().unwrap_or(0.0);
                    let gross = item["grossAmount"].as_f64().unwrap_or(0.0);
                    let discount = item["discountAmount"].as_f64().unwrap_or(0.0);
                    let net = item["netAmount"].as_f64().unwrap_or(0.0);
                    total_qty += qty;
                    total_gross += gross;
                    total_discount += discount;
                    total_net += net;
                    let model = item["model"].as_str().unwrap_or("Unknown").to_string();
                    let entry = by_model.entry(model).or_insert((0.0, 0.0));
                    entry.0 += qty;
                    entry.1 += net;
                }
                let mut top_models: Vec<CopilotModelUsage> = by_model
                    .into_iter()
                    .map(|(model, (quantity, net_amount))| CopilotModelUsage {
                        model,
                        quantity,
                        net_amount,
                    })
                    .collect();
                top_models.sort_by(|a, b| {
                    b.quantity
                        .total_cmp(&a.quantity)
                        .then_with(|| a.model.cmp(&b.model))
                });
                top_models.truncate(5);
                Ok(Some(UserCopilotUsage {
                    plan: None,
                    quota_reset_date: None,
                    entitlement: None,
                    remaining: None,
                    percent_remaining: None,
                    unlimited: false,
                    premium_requests: Some(total_qty),
                    gross_amount: Some(total_gross),
                    discount_amount: Some(total_discount),
                    net_amount: Some(total_net),
                    top_models,
                }))
            }
            Err(GitHubError::NotFound | GitHubError::Denied) => Ok(None),
            Err(error) => Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{AccountScope, ApiRequest, ApiResponse, GitHubClients, Transport};
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn user_copilot_seat_and_premium_usage_parse_self_and_enterprise_billing() {
        struct CopilotFixture;
        impl Transport for CopilotFixture {
            fn request<'a>(
                &'a self,
                _: &'a AccountScope,
                request: ApiRequest,
            ) -> super::super::transport::ApiFuture<'a> {
                Box::pin(async move {
                    let body = if request.path == "/users/team" {
                        json!({"login":"team","type":"Organization"})
                    } else if request.path == "/orgs/team/members/bob/copilot" {
                        json!({
                            "assignee":{"login":"bob"},
                            "plan_type":"enterprise",
                            "created_at":"2026-01-01T00:00:00Z",
                            "last_activity_at":"2026-10-15T11:00:00Z",
                            "last_activity_editor":"vscode/1.99",
                            "pending_cancellation_date":null
                        })
                    } else if request.path == "/copilot_internal/user" {
                        json!({
                            "copilot_plan":"enterprise",
                            "quota_reset_date":"2026-11-01",
                            "quota_snapshots":{"premium_interactions":{"entitlement":1000,"remaining":750,"percent_remaining":75.0,"unlimited":false}}
                        })
                    } else if request
                        .path
                        .starts_with("/enterprises/acme-ent/settings/billing/premium_request/usage")
                    {
                        json!({"usageItems":[
                            {"model":"claude-sonnet-4","grossQuantity":40.0,"grossAmount":1.6,"discountAmount":1.6,"netAmount":0.0},
                            {"model":"gpt-5","grossQuantity":10.0,"grossAmount":0.4,"discountAmount":0.0,"netAmount":0.4}
                        ]})
                    } else {
                        return Err(GitHubError::NotFound);
                    };
                    Ok(ApiResponse {
                        status: 200,
                        headers: Default::default(),
                        body,
                    })
                })
            }
        }
        let client = GitHubClients::with_transport(Arc::new(CopilotFixture))
            .for_account(AccountScope::new("alice", "team").unwrap());

        let seat = client
            .user_copilot_seat("bob", true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(seat.plan_type.as_deref(), Some("enterprise"));
        assert_eq!(seat.last_activity_editor.as_deref(), Some("vscode/1.99"));

        let self_usage = client
            .user_copilot_premium_usage("alice", Some("acme-ent"), true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(self_usage.entitlement, Some(1000));
        assert_eq!(self_usage.remaining, Some(750));
        assert_eq!(self_usage.premium_requests, Some(250.0));

        let member_usage = client
            .user_copilot_premium_usage("bob", Some("acme-ent"), true)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(member_usage.premium_requests, Some(50.0));
        assert_eq!(member_usage.net_amount, Some(0.4));
        assert_eq!(member_usage.top_models[0].model, "claude-sonnet-4");
    }
}
