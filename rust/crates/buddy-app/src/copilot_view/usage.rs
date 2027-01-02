use std::collections::BTreeMap;

use crate::runtime::Runtime;
use crate::settings::Settings;
use crate::zoom::zpx;
#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
use buddy_core::codex_usage::{self, UsageSnapshot};
use buddy_core::config::{GitHubAccount, GitHubConfig, UsageProvider};
use buddy_core::copilot_usage::history::{History, Page};
use buddy_core::copilot_usage::{self, BillingSnapshot, UsagePool};
use gpui_kit::FontWeight;
use gpui_kit::assets::IconName;
use gpui_kit::base::{Disableable, Selectable};
use gpui_kit::component::button::Button;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme, Icon, h_flex, progress::ProgressCircle, v_flex};
use gpui_kit::{
    AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render,
    StatefulInteractiveElement, Styled, TestSupportExt as _, Window, div,
};
use jiff::Timestamp;

// The destinations of Electron's AccountQuotaCard and CodexUsageCard footer links.
const COPILOT_SETTINGS_URL: &str = "https://github.com/settings/copilot";
const CODEX_USAGE_SETTINGS_URL: &str = "https://chatgpt.com/codex/settings/usage";

type RefreshReply = (
    Option<Result<UsageSnapshot, codex_usage::FetchError>>,
    Option<Result<UsagePool, String>>,
    Option<Result<BillingSnapshot, String>>,
    Option<Result<(), String>>,
);

#[cfg(test)]
type TestUsageFetcher =
    std::sync::Arc<dyn Fn(&GitHubAccount, usize) -> CachedAccountUsage + Send + Sync>;

#[derive(Clone)]
struct CachedAccountUsage {
    pool: Option<UsagePool>,
    billing: Option<BillingSnapshot>,
    codex: Option<UsageSnapshot>,
    error: Option<String>,
    fetched_at: Option<Timestamp>,
}

fn format_timestamp_utc(ts: Timestamp) -> String {
    ts.strftime("%Y-%m-%d %H:%M UTC").to_string()
}

fn plan_badge_label(account: &GitHubAccount, billing: Option<&BillingSnapshot>) -> &'static str {
    if let Some(b) = billing {
        match b.usage.seat_plan.as_str() {
            "enterprise" => return "Enterprise",
            "business" => return "Business",
            _ => {}
        }
    }
    if account.username.eq_ignore_ascii_case(&account.org) || account.org.trim().is_empty() {
        "Individual"
    } else {
        "Org Pool"
    }
}

fn format_fetched_badge(
    fetched_at: Option<Timestamp>,
    billing: Option<&BillingSnapshot>,
    codex: Option<&UsageSnapshot>,
) -> Option<String> {
    if let Some(ts) = billing.map(|b| b.fetched_at).or(fetched_at) {
        return Some(format!("Updated {}", ts.strftime("%H:%M UTC")));
    }
    if let Some(ms) = codex.map(|c| c.fetched_at).filter(|&ms| ms > 0)
        && let Ok(ts) = Timestamp::from_millisecond(ms)
    {
        return Some(format!("Updated {}", ts.strftime("%H:%M UTC")));
    }
    None
}

pub(super) struct UsageView {
    enterprise: Entity<super::enterprise::EnterpriseView>,
    config: GitHubConfig,
    selected: usize,
    pool: Option<UsagePool>,
    billing: Option<BillingSnapshot>,
    codex: Option<UsageSnapshot>,
    /// Retained last-successful Codex snapshot for warning fallback when a refresh fails.
    last_codex: Option<UsageSnapshot>,
    /// Per-account snapshots for cross-account totals and the all-accounts overview grid.
    account_snapshots: BTreeMap<usize, CachedAccountUsage>,
    last_period: (i32, u32),
    history: Option<Page>,
    history_period: Option<(i32, u32)>,
    year: Entity<InputState>,
    month: Entity<InputState>,
    busy: bool,
    auto_loaded: bool,
    error: Option<String>,
    history_error: Option<String>,
    notice: Option<String>,
    #[cfg(test)]
    test_fetcher: Option<TestUsageFetcher>,
}
struct UsageCardData<'a> {
    card_index: usize,
    account: Option<&'a GitHubAccount>,
    pool: Option<&'a UsagePool>,
    billing: Option<&'a BillingSnapshot>,
    codex: Option<&'a UsageSnapshot>,
    error: Option<&'a str>,
    fetched_at: Option<Timestamp>,
    is_selected: bool,
    show_stale_fallback: bool,
}

impl UsageView {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (now_year, now_month) = copilot_usage::utc_year_month(Timestamp::now());
        let year = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(now_year.to_string())
                .placeholder("Year")
        });
        let month = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(now_month.to_string())
                .placeholder("Month")
        });
        for input in [&year, &month] {
            cx.subscribe(input, |_, _, _: &InputEvent, cx| cx.notify())
                .detach();
        }
        // 5-minute month-rollover check (only refreshes when UTC year/month changes).
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(300))
                    .await;
                if this
                    .update(cx, |this, cx| {
                        let current = copilot_usage::utc_year_month(Timestamp::now());
                        if current != this.last_period && !this.busy {
                            this.last_period = current;
                            if !this.config.accounts.is_empty() {
                                this.refresh_all(cx);
                            }
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        })
        .detach();
        Self {
            enterprise: cx.new(|cx| super::enterprise::EnterpriseView::new(window, cx)),
            config: GitHubConfig::default(),
            selected: 0,
            pool: None,
            billing: None,
            codex: None,
            last_codex: None,
            account_snapshots: BTreeMap::new(),
            last_period: (now_year, now_month),
            history: None,
            history_period: None,
            year,
            month,
            busy: false,
            auto_loaded: false,
            error: None,
            history_error: None,
            notice: None,
            #[cfg(test)]
            test_fetcher: None,
        }
    }
    pub fn activate(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let config = Settings::global(cx).config.github.clone();
        if config != self.config {
            self.config = config;
            self.selected = 0;
            self.account_snapshots.clear();
            self.clear();
            self.auto_loaded = false;
        }
        self.enterprise
            .update(cx, |enterprise, cx| enterprise.activate(cx));
        if !self.config.accounts.is_empty()
            && !self.auto_loaded
            && self.account_snapshots.is_empty()
            && self.pool.is_none()
            && self.billing.is_none()
            && self.codex.is_none()
            && cx.has_global::<Runtime>()
        {
            self.auto_loaded = true;
            self.refresh_all_internal(false, cx);
        }
    }
    fn clear(&mut self) {
        self.pool = None;
        self.billing = None;
        self.codex = None;
        self.last_codex = None;
        self.history = None;
        self.history_period = None;
        self.error = None;
        self.history_error = None;
        self.notice = None;
    }

    fn select_account(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.busy || index >= self.config.accounts.len() || self.selected == index {
            return;
        }
        self.selected = index;
        self.history = None;
        self.history_period = None;
        self.history_error = None;
        self.notice = None;
        if let Some(cached) = self.account_snapshots.get(&index).cloned() {
            self.pool = cached.pool;
            self.billing = cached.billing;
            self.codex = cached.codex;
            self.error = cached.error;
            cx.notify();
        } else {
            self.pool = None;
            self.billing = None;
            self.codex = None;
            self.error = None;
            self.refresh(cx);
            cx.notify();
        }
    }

    fn refresh_all(&mut self, cx: &mut Context<Self>) {
        self.refresh_all_internal(true, cx);
    }

    fn refresh_all_internal(&mut self, refresh_enterprise: bool, cx: &mut Context<Self>) {
        if self.busy || !cx.has_global::<Runtime>() || self.config.accounts.is_empty() {
            return;
        }
        let accounts = self.config.accounts.clone();
        let config = self.config.clone();
        let enterprise = Settings::global(cx).config.ui.enterprise_slug.clone();
        self.auto_loaded = true;
        self.busy = true;
        self.error = None;
        self.notice = None;
        if refresh_enterprise {
            self.enterprise
                .update(cx, |enterprise, cx| enterprise.refresh(cx));
        }
        #[cfg(test)]
        let test_fetcher = self.test_fetcher.clone();
        let rx = Runtime::global(cx).spawn(async move {
            #[cfg(test)]
            if let Some(fetcher) = test_fetcher {
                return accounts
                    .into_iter()
                    .enumerate()
                    .map(|(index, account)| (index, fetcher(&account, index)))
                    .collect();
            }
            let now = Timestamp::now();
            let first_codex = accounts
                .iter()
                .position(|a| config.effective_usage_provider(a) == Some(UsageProvider::Codex));
            let mut results = Vec::new();
            for (index, account) in accounts.into_iter().enumerate() {
                let is_codex =
                    config.effective_usage_provider(&account) == Some(UsageProvider::Codex);
                if is_codex {
                    let (codex, error) = if Some(index) == first_codex {
                        match codex_usage::fetch().await {
                            Ok(data) => (Some(data), None),
                            Err(err) => (None, Some(err.to_string())),
                        }
                    } else {
                        (
                            None,
                            Some("The local Codex login is assigned to the first configured Codex usage account. Choose Copilot for this account in Settings.".into()),
                        )
                    };
                    results.push((
                        index,
                        CachedAccountUsage {
                            pool: None,
                            billing: None,
                            codex,
                            error,
                            fetched_at: Some(now),
                        },
                    ));
                } else {
                    let (pool, billing) = futures::join!(
                        copilot_usage::fetch_account_pool(&account, now),
                        copilot_usage::fetch_billing(&account, now, Some(&enterprise))
                    );
                    let mut errors = Vec::new();
                    let pool = match pool {
                        Ok(data) => Some(data),
                        Err(_) => {
                            errors.push("Copilot allowance is unavailable for this account and organization.".to_string());
                            None
                        }
                    };
                    let billing = match billing {
                        Ok(data) => Some(data),
                        Err(err) => {
                            errors.push(err);
                            None
                        }
                    };
                    results.push((
                        index,
                        CachedAccountUsage {
                            pool,
                            billing,
                            codex: None,
                            error: (!errors.is_empty()).then(|| errors.join(" ")),
                            fetched_at: Some(now),
                        },
                    ));
                }
            }
            results
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            let _ = this.update(cx, |this, cx| {
                this.busy = false;
                if let Ok(entries) = result {
                    for (idx, cached) in entries {
                        if let Some(codex) = &cached.codex {
                            this.last_codex = Some(codex.clone());
                        }
                        if idx == this.selected {
                            this.pool = cached.pool.clone();
                            this.billing = cached.billing.clone();
                            this.codex = cached.codex.clone();
                            this.error = cached.error.clone();
                        }
                        this.account_snapshots.insert(idx, cached);
                    }
                    this.notice = Some("Refreshed all configured accounts.".into());
                } else {
                    this.error = Some("The usage refresh stopped. Try again.".into());
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
    fn account(&self) -> Option<GitHubAccount> {
        self.config.accounts.get(self.selected).cloned()
    }
    fn selected_owns_codex_login(&self) -> bool {
        self.config.accounts.iter().position(|account| {
            self.config.effective_usage_provider(account) == Some(UsageProvider::Codex)
        }) == Some(self.selected)
    }
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.busy || !cx.has_global::<Runtime>() {
            return;
        }
        let Some(account) = self.account() else {
            return;
        };
        let codex = self.config.effective_usage_provider(&account) == Some(UsageProvider::Codex);
        if codex && !self.selected_owns_codex_login() {
            self.error=Some("The local Codex login is assigned to the first configured Codex usage account. Choose Copilot for this account in Settings.".into());
            cx.notify();
            return;
        }
        self.busy = true;
        self.pool = None;
        self.billing = None;
        self.codex = None;
        self.error = None;
        self.notice = None;
        let backend = History::new(&buddy_core::convex_data::convex_url());
        let enterprise = Settings::global(cx).config.ui.enterprise_slug.clone();
        #[cfg(test)]
        let test_fetcher = self.test_fetcher.clone();
        #[cfg(test)]
        let selected_index = self.selected;
        let rx = Runtime::global(cx).spawn(async move {
            #[cfg(test)]
            if let Some(fetcher) = test_fetcher {
                let cached = fetcher(&account, selected_index);
                let codex_res = cached.codex.map(Ok);
                let pool_res = cached.pool.map(Ok);
                let billing_res = cached.billing.map(Ok);
                return (codex_res, pool_res, billing_res, None);
            }
            if codex {
                return (Some(codex_usage::fetch().await), None, None, None);
            }
            let now = Timestamp::now();
            let (pool, billing) = futures::join!(
                copilot_usage::fetch_account_pool(&account, now),
                copilot_usage::fetch_billing(&account, now, Some(&enterprise))
            );
            let save = if let Ok(billing) = &billing {
                Some(match backend {
                    Ok(backend) => backend.store(&account, billing).await,
                    Err(error) => Err(error),
                })
            } else {
                None
            };
            (None, Some(pool), Some(billing), save)
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                this.finish_refresh(result);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
    fn finish_refresh(
        &mut self,
        result: Result<RefreshReply, futures::channel::oneshot::Canceled>,
    ) {
        self.busy = false;
        match result {
            Ok((codex, pool, billing, save)) => {
                let mut errors = Vec::new();
                if let Some(result) = codex {
                    self.codex = match result {
                        Ok(data) => {
                            self.last_codex = Some(data.clone());
                            Some(data)
                        }
                        Err(error) => {
                            errors.push(error.to_string());
                            None
                        }
                    };
                }
                if let Some(result) = pool {
                    self.pool = match result {
                        Ok(data) => Some(data),
                        Err(_) => {
                            errors.push("Copilot allowance is unavailable for this account and organization.".into());
                            None
                        }
                    };
                }
                if let Some(result) = billing {
                    self.billing = match result {
                        Ok(data) => Some(data),
                        Err(error) => {
                            errors.push(error);
                            None
                        }
                    };
                }
                self.error = (!errors.is_empty()).then(|| errors.join(" "));
                if self.pool.is_some()
                    || self.billing.is_some()
                    || self.codex.is_some()
                    || self.error.is_some()
                {
                    self.account_snapshots.insert(
                        self.selected,
                        CachedAccountUsage {
                            pool: self.pool.clone(),
                            billing: self.billing.clone(),
                            codex: self.codex.clone(),
                            error: self.error.clone(),
                            fetched_at: Some(Timestamp::now()),
                        },
                    );
                }
                if let Some(result) = save {
                    self.notice = Some(match result {
                        Ok(()) => "Billing snapshot saved to history.".into(),
                        Err(error) => error,
                    });
                }
            }
            Err(_) => {
                self.pool = None;
                self.billing = None;
                self.codex = None;
                self.error = Some("The usage request stopped. Try refreshing.".into());
            }
        }
    }
    fn load_history(&mut self, older: bool, cx: &mut Context<Self>) {
        if self.busy || !cx.has_global::<Runtime>() {
            return;
        }
        let Some(account) = self.account() else {
            return;
        };
        let year = self.year.read(cx).value().trim().parse::<i32>();
        let month = self.month.read(cx).value().trim().parse::<u32>();
        let (Ok(year), Ok(month)) = (year, month) else {
            self.history_error = Some("Enter a numeric billing year and month.".into());
            cx.notify();
            return;
        };
        if older && self.history_period != Some((year, month)) {
            self.history_error =
                Some("Load the selected period before requesting older snapshots.".into());
            cx.notify();
            return;
        }
        let backend = match History::new(&buddy_core::convex_data::convex_url()) {
            Ok(backend) => backend,
            Err(error) => {
                self.history_error = Some(error);
                cx.notify();
                return;
            }
        };
        let cursor = if older {
            self.history
                .as_ref()
                .map(|page| page.continue_cursor.clone())
        } else {
            None
        };
        self.busy = true;
        self.history_error = None;
        let rx = Runtime::global(cx)
            .spawn(async move { backend.page(&account, year, month, cursor.as_deref()).await });
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(Ok(page)) => {
                        this.history = Some(page);
                        this.history_period = Some((year, month));
                    }
                    Ok(Err(error)) => this.history_error = Some(error),
                    Err(_) => {
                        this.history_error =
                            Some("Usage history is unavailable. Try refreshing.".into())
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }
    fn render_copilot_card(
        &self,
        data: UsageCardData<'_>,
        cx: &mut Context<Self>,
    ) -> gpui_kit::Div {
        let UsageCardData {
            card_index,
            account,
            pool,
            billing,
            error,
            fetched_at,
            is_selected,
            ..
        } = data;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let border = if is_selected {
            theme.primary
        } else {
            theme.border
        };
        let now = Timestamp::now();
        let username = account
            .map(|a| a.username.as_str())
            .filter(|u| !u.is_empty())
            .unwrap_or("Active account");
        let org = account.map(|a| a.org.as_str()).unwrap_or("");
        let plan_label = account
            .map(|a| plan_badge_label(a, billing))
            .unwrap_or("Copilot");
        let fetched_label = format_fetched_badge(fetched_at, billing, None);

        let mut card =
            v_flex()
                .min_w(zpx(340.0))
                .flex_1()
                .gap_3()
                .p_3()
                .rounded(zpx(10.0))
                .border_1()
                .border_color(border)
                .bg(theme.secondary)
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Zap)
                                        .size(zpx(15.0))
                                        .text_color(theme.info),
                                )
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(zpx(14.0))
                                        .child(format!("@{username}")),
                                )
                                .children((!org.is_empty()).then(|| {
                                    div()
                                        .px_2()
                                        .py(zpx(1.0))
                                        .rounded(zpx(4.0))
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_size(zpx(11.0))
                                        .text_color(muted)
                                        .child(org.to_string())
                                }))
                                .child(
                                    div()
                                        .px_2()
                                        .py(zpx(1.0))
                                        .rounded(zpx(4.0))
                                        .bg(theme.primary.opacity(0.15))
                                        .text_size(zpx(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary)
                                        .child(plan_label),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .children(fetched_label.map(|ts| {
                                    div().text_size(zpx(10.0)).text_color(muted).child(ts)
                                }))
                                .children(account.map(|_| {
                                    Button::new(("copilot-card-select", card_index))
                                        .label(if is_selected { "Selected" } else { "History" })
                                        .selected(is_selected)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_account(card_index, cx);
                                        }))
                                })),
                        ),
                );

        if let Some(pool) = pool {
            let metrics = copilot_usage::compute_pool_metrics(pool, now);
            let used_color = if metrics.used_percent >= 90.0 {
                danger
            } else if metrics.used_percent >= 70.0 {
                theme.warning
            } else {
                theme.success
            };
            let used_ring = ProgressCircle::new(("copilot-used-ring", card_index))
                .size(zpx(88.0))
                .color(used_color)
                .value(metrics.used_percent.clamp(0.0, 100.0) as f32)
                .accessibility_label(format!(
                    "{username} Copilot used {:.1}%",
                    metrics.used_percent
                ))
                .text_color(used_color)
                .child(
                    v_flex()
                        .items_center()
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .font_weight(FontWeight::BOLD)
                                .text_size(zpx(15.0))
                                .child(format!("{:.0}%", metrics.used_percent)),
                        )
                        .child(div().text_size(zpx(9.0)).text_color(muted).child("USED")),
                );

            let proj_ring = metrics.projected_percent.map(|proj_pct| {
                let proj_color = if proj_pct >= 100.0 {
                    danger
                } else if proj_pct >= 80.0 {
                    theme.warning
                } else {
                    theme.info
                };
                ProgressCircle::new(("copilot-proj-ring", card_index))
                    .size(zpx(88.0))
                    .color(proj_color)
                    .value(proj_pct.clamp(0.0, 100.0) as f32)
                    .accessibility_label(format!("{username} Copilot projected {proj_pct:.1}%"))
                    .text_color(proj_color)
                    .child(
                        v_flex()
                            .items_center()
                            .child(
                                div()
                                    .font_family(theme.mono_font_family.clone())
                                    .font_weight(FontWeight::BOLD)
                                    .text_size(zpx(15.0))
                                    .child(format!("{proj_pct:.0}%")),
                            )
                            .child(div().text_size(zpx(9.0)).text_color(muted).child("PROJ.")),
                    )
            });

            let burn_label = metrics
                .daily_burn_rate
                .map(|rate| format!("{rate:.1} / day"))
                .unwrap_or_else(|| "—".into());
            let reset_days_label = if metrics.days_until_reset == 1 {
                "1 day left".to_string()
            } else {
                format!("{} days left", metrics.days_until_reset)
            };

            let metrics_box = v_flex()
                .flex_1()
                .gap_1()
                .child(div().text_size(zpx(12.0)).font_weight(FontWeight::MEDIUM).child(format!(
                    "AI Credits: {} used / {} included · {} remaining",
                    metrics.used, metrics.allotment, metrics.remaining
                )))
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_3()
                        .text_size(zpx(11.0))
                        .text_color(muted)
                        .child(format!("Burn: {burn_label}"))
                        .child(format!("Reset: {reset_days_label}"))
                        .child(format!("Overage: ${:.2}", metrics.overage_cost)),
                )
                .children(metrics.projected_total.map(|proj_total| {
                    let est_ov = metrics.projected_overage_cost.unwrap_or(0.0);
                    div()
                        .text_size(zpx(11.0))
                        .text_color(if est_ov > 0.0 { theme.warning } else { muted })
                        .child(format!(
                            "Projected period total: {proj_total} credits · Est. overage: ${est_ov:.2}"
                        ))
                }))
                .child(
                    div()
                        .text_size(zpx(10.0))
                        .text_color(muted)
                        .child(format!("Resets {}", format_timestamp_utc(pool.reset_at))),
                );

            card = card
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .gap_3()
                        .child(used_ring)
                        .children(proj_ring)
                        .child(metrics_box),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .text_size(zpx(10.0))
                                .text_color(muted)
                                .child(
                                    if account.is_some_and(|a| {
                                        !a.username.eq_ignore_ascii_case(&a.org)
                                            && !a.org.is_empty()
                                    }) {
                                        "Org Pool"
                                    } else {
                                        "Allowance Pool"
                                    },
                                )
                                .child(format!("{:.1}%", metrics.used_percent)),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(zpx(6.0))
                                .rounded_sm()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(
                                            (metrics.used_percent.clamp(0.0, 100.0) / 100.0) as f32,
                                        ))
                                        .bg(used_color),
                                ),
                        ),
                );
        }

        if let Some(billing) = billing {
            if let Some(personal) = billing.personal_used {
                let org_total = pool
                    .map(|p| p.used as f64)
                    .unwrap_or(billing.usage.premium_requests as f64);
                let share = billing.share_of_org_percent(org_total).unwrap_or(0.0);
                card = card.child(
                    v_flex()
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .text_size(zpx(11.0))
                                .child(format!("My share: {personal:.0} credits"))
                                .child(
                                    div().text_color(muted).child(format!("{share:.1}% of org")),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(zpx(6.0))
                                .rounded_sm()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(
                                            (share.clamp(0.0, 100.0) / 100.0) as f32,
                                        ))
                                        .bg(theme.info),
                                ),
                        ),
                );
            }
            let proj_spend = copilot_usage::budget::projected_spend(
                billing.usage.net_cost,
                billing.year,
                billing.month,
                billing.fetched_at,
            );
            card = card.child(
                v_flex()
                    .gap_1()
                    .pt_2()
                    .border_t_1()
                    .border_color(theme.border)
                    .child(div().text_size(zpx(11.0)).child(format!(
                        "Billing {}-{:02} · Gross ${:.2} · Discount ${:.2} · Net ${:.2} · {:.0} seats",
                        billing.year,
                        billing.month,
                        billing.usage.gross_cost,
                        billing.usage.discount,
                        billing.usage.net_cost,
                        billing.usage.business_seats + 0.0
                    )))
                    .children(proj_spend.map(|proj| {
                        let over = billing
                            .budget_amount
                            .filter(|&b| proj > b)
                            .map(|b| proj - b);
                        div()
                            .text_size(zpx(11.0))
                            .text_color(if over.is_some() { theme.warning } else { muted })
                            .child(match over {
                                Some(diff) => format!(
                                    "Projected period spend: ${proj:.2} (over budget by ${diff:.2})"
                                ),
                                None => format!("Projected period spend: ${proj:.2}"),
                            })
                    }))
                    .child(div().text_size(zpx(11.0)).text_color(muted).child(
                        match billing.budget_amount {
                            Some(amount) => format!("Monthly Copilot budget: ${amount:.2}"),
                            None if billing.budget_unavailable => {
                                "Budget unavailable. Billing spend remains available.".into()
                            }
                            None => "No Copilot budget was returned.".into(),
                        },
                    ))
                    .children(billing.budget_amount.filter(|&b| b > 0.0).map(|budget| {
                        let spent_pct =
                            ((billing.usage.net_cost / budget) * 100.0).clamp(0.0, 100.0);
                        div()
                            .w_full()
                            .h(zpx(6.0))
                            .rounded_sm()
                            .bg(theme.muted)
                            .overflow_hidden()
                            .child(
                                div()
                                    .h_full()
                                    .w(gpui_kit::relative((spent_pct / 100.0) as f32))
                                    .bg(if spent_pct >= 90.0 { danger } else { theme.info }),
                            )
                    }))
                    .children(billing.prevent_further_usage.then(|| {
                        div()
                            .text_size(zpx(10.0))
                            .text_color(muted)
                            .child("This budget prevents further usage when its limit is reached.")
                    })),
            );
        }

        if let Some(err) = error {
            card = card.child(
                div()
                    .text_size(zpx(11.0))
                    .text_color(danger)
                    .child(err.to_string()),
            );
        } else if pool.is_none() && billing.is_none() {
            card = card.child(
                div()
                    .text_size(zpx(11.0))
                    .text_color(muted)
                    .child(if self.busy {
                        "Loading Copilot usage…"
                    } else {
                        "No usage loaded yet. Click Refresh all accounts."
                    }),
            );
        }

        if pool.is_some() {
            let settings_btn = if is_selected {
                Button::new("copilot-usage-github-settings")
            } else {
                Button::new(("copilot-usage-github-settings", card_index))
            };
            card = card.child(
                h_flex().justify_end().child(
                    settings_btn
                        .label("Open Copilot settings on GitHub")
                        .icon(IconName::ExternalLink)
                        .tooltip("Open Copilot settings on GitHub")
                        .on_click(|_, _, cx| cx.open_url(COPILOT_SETTINGS_URL)),
                ),
            );
        }
        card
    }

    fn render_codex_card(&self, data: UsageCardData<'_>, cx: &mut Context<Self>) -> gpui_kit::Div {
        let UsageCardData {
            card_index,
            account,
            codex,
            error,
            fetched_at,
            is_selected,
            show_stale_fallback,
            ..
        } = data;
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let border = if is_selected {
            theme.primary
        } else {
            theme.border
        };
        let username = account
            .map(|a| a.username.as_str())
            .filter(|u| !u.is_empty())
            .unwrap_or("Local Codex");
        let org = account.map(|a| a.org.as_str()).unwrap_or("");
        let plan_label = codex
            .and_then(|c| c.plan_type.as_deref())
            .unwrap_or("Codex");
        let fetched_label = format_fetched_badge(fetched_at, None, codex);

        let mut card =
            v_flex()
                .min_w(zpx(340.0))
                .flex_1()
                .gap_3()
                .p_3()
                .rounded(zpx(10.0))
                .border_1()
                .border_color(border)
                .bg(theme.secondary)
                .child(
                    h_flex()
                        .flex_wrap()
                        .items_center()
                        .justify_between()
                        .gap_2()
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .gap_2()
                                .child(
                                    Icon::new(IconName::Sparkles)
                                        .size(zpx(15.0))
                                        .text_color(theme.primary),
                                )
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(zpx(14.0))
                                        .child(format!("@{username}")),
                                )
                                .children((!org.is_empty()).then(|| {
                                    div()
                                        .px_2()
                                        .py(zpx(1.0))
                                        .rounded(zpx(4.0))
                                        .bg(theme.background)
                                        .border_1()
                                        .border_color(theme.border)
                                        .text_size(zpx(11.0))
                                        .text_color(muted)
                                        .child(org.to_string())
                                }))
                                .child(
                                    div()
                                        .px_2()
                                        .py(zpx(1.0))
                                        .rounded(zpx(4.0))
                                        .bg(theme.primary.opacity(0.15))
                                        .text_size(zpx(10.0))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme.primary)
                                        .child(format!("Codex · {plan_label}")),
                                ),
                        )
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .children(fetched_label.map(|ts| {
                                    div().text_size(zpx(10.0)).text_color(muted).child(ts)
                                }))
                                .children(account.map(|_| {
                                    Button::new(("codex-card-select", card_index))
                                        .label(if is_selected { "Selected" } else { "Select" })
                                        .selected(is_selected)
                                        .disabled(self.busy)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.select_account(card_index, cx);
                                        }))
                                })),
                        ),
                );

        if let Some(codex) = codex {
            for (i, window) in codex.windows.iter().enumerate() {
                let metric = |label: &'static str, value: f64| {
                    v_flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .font_family(theme.mono_font_family.clone())
                                .font_weight(FontWeight::BOLD)
                                .text_size(zpx(16.0))
                                .child(format!("{value:.1}%")),
                        )
                        .child(div().text_size(zpx(10.0)).text_color(muted).child(label))
                };
                let gauge = |label: &'static str, value: f64| {
                    let color = if value >= 85.0 { danger } else { theme.success };
                    ProgressCircle::new((label, card_index * 16 + i))
                        .size(zpx(88.0))
                        .color(color)
                        .value(value.clamp(0.0, 100.0) as f32)
                        .accessibility_label(format!("{} {label} {value:.1}%", window.label))
                        .text_color(color)
                        .child(metric(label, value))
                };
                card = card.child(
                    v_flex()
                        .p_2()
                        .gap_2()
                        .rounded(zpx(8.0))
                        .bg(theme.primary.opacity(0.08))
                        .border_1()
                        .border_color(theme.primary.opacity(0.24))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(zpx(12.0))
                                .child(window.label.clone()),
                        )
                        .child(
                            h_flex()
                                .flex_wrap()
                                .justify_around()
                                .gap_2()
                                .child(gauge("USED", window.used_percent))
                                .child(metric("REMAINING", window.remaining_percent))
                                .child(gauge("PROJECTED", window.projected_percent)),
                        )
                        .child(
                            div()
                                .text_color(muted)
                                .text_size(zpx(10.0))
                                .child(format!("Resets {}", window.reset_at)),
                        ),
                );
            }
            let settings_btn = if is_selected {
                Button::new("codex-usage-settings")
            } else {
                Button::new(("codex-usage-settings", card_index))
            };
            card = card.child(
                h_flex().justify_end().child(
                    settings_btn
                        .label("Usage settings")
                        .icon(IconName::ExternalLink)
                        .on_click(|_, _, cx| cx.open_url(CODEX_USAGE_SETTINGS_URL)),
                ),
            );
        } else if show_stale_fallback
            && let Some(stale) = &self.last_codex
            && error.is_some()
        {
            let stale_el = if is_selected {
                div()
                    .id("copilot-usage-codex-stale")
                    .role(gpui_kit::Role::Status)
                    .aria_label("Showing last successful Codex usage (refresh failed):")
                    .test_support()
                    .text_color(theme.warning)
                    .text_size(zpx(11.0))
                    .child("Showing last successful Codex usage (refresh failed):")
                    .into_any_element()
            } else {
                div()
                    .id(("copilot-usage-codex-stale-card", card_index))
                    .role(gpui_kit::Role::Status)
                    .aria_label("Showing last successful Codex usage (refresh failed):")
                    .text_color(theme.warning)
                    .text_size(zpx(11.0))
                    .child("Showing last successful Codex usage (refresh failed):")
                    .into_any_element()
            };
            card = card.child(stale_el);
            for window in &stale.windows {
                card = card.child(div().text_size(zpx(11.0)).text_color(muted).child(format!(
                    "{}: {:.1}% used · {:.1}% remaining · Resets {}",
                    window.label, window.used_percent, window.remaining_percent, window.reset_at
                )));
            }
        } else if error.is_none() {
            card = card.child(
                div()
                    .text_size(zpx(11.0))
                    .text_color(muted)
                    .child(if self.busy {
                        "Loading Codex allowance…"
                    } else {
                        "No Codex allowance loaded yet."
                    }),
            );
        }

        if let Some(err) = error {
            card = card.child(
                div()
                    .text_size(zpx(11.0))
                    .text_color(danger)
                    .child(err.to_string()),
            );
        }
        card
    }
}
impl Render for UsageView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let danger = theme.danger;
        let codex_account = self.account().is_some_and(|account| {
            self.config.effective_usage_provider(&account) == Some(UsageProvider::Codex)
        });
        let mut accounts = h_flex().flex_wrap().gap_2();
        for (index, account) in self.config.accounts.iter().enumerate() {
            let provider =
                if self.config.effective_usage_provider(account) == Some(UsageProvider::Codex) {
                    "Codex"
                } else {
                    "Copilot"
                };
            accounts = accounts.child(
                Button::new(("copilot-usage-account", index))
                    .label(format!(
                        "{} / {} · {provider}",
                        account.username, account.org
                    ))
                    .selected(self.selected == index)
                    .disabled(self.busy)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_account(index, cx);
                    })),
            );
        }
        let mut view = v_flex()
            .id("copilot-usage-scroll")
            .size_full()
            .gap_3()
            .overflow_y_scroll()
            .child(
                h_flex()
                    .gap_3()
                    .pb_1()
                    .child(
                        h_flex()
                            .justify_center()
                            .size(zpx(40.))
                            .rounded(zpx(10.))
                            .bg(gpui_kit::linear_gradient(
                                135.,
                                gpui_kit::linear_color_stop(theme.success, 0.),
                                gpui_kit::linear_color_stop(theme.info, 1.),
                            ))
                            .text_color(theme.background)
                            .child(Icon::new(IconName::Zap).size(zpx(20.))),
                    )
                    .child(
                        v_flex()
                            .child(
                                div()
                                    .text_size(zpx(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if codex_account && self.config.accounts.len() == 1 {
                                        "Codex Usage"
                                    } else {
                                        "Usage and billing"
                                    }),
                            )
                            .child(
                                div()
                                    .text_color(muted)
                                    .text_size(zpx(12.))
                                    .child(if codex_account && self.config.accounts.len() == 1 {
                                        "Rolling allowance windows from the local Codex sign-in"
                                    } else {
                                        "Multi-account Copilot AI Credits, org pools, and Codex rolling windows"
                                    }),
                            ),
                    ),
            )
            .child(accounts)
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        Button::new("copilot-usage-refresh")
                            .label(if self.busy {
                                "Loading…"
                            } else {
                                "Refresh usage"
                            })
                            .disabled(self.busy || self.account().is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                    .child(
                        Button::new("copilot-usage-refresh-all")
                            .label("Refresh all accounts")
                            .disabled(self.busy || self.config.accounts.is_empty())
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_all(cx))),
                    )
                    .child(
                        Button::new("copilot-usage-reload-accounts")
                            .label("Reload accounts from Settings")
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.activate(cx);
                                cx.notify();
                            })),
                    ),
            );

        if let Some(notice) = &self.notice {
            view = view.child(div().text_color(muted).child(notice.clone()));
        }

        // Header Org Pool & aggregate summary bar across all loaded accounts.
        if !self.account_snapshots.is_empty() {
            let mut total_used = 0i64;
            let mut total_allotment = 0i64;
            let mut total_overage = 0.0f64;
            let mut total_spend = 0.0f64;
            let mut total_projected_spend = 0.0f64;
            let mut total_projected_credits = 0i64;
            let mut total_est_overage = 0.0f64;
            let now = Timestamp::now();
            let mut seen_pool_orgs = std::collections::HashSet::new();
            let mut seen_billing_orgs = std::collections::HashSet::new();
            let mut seen_org_names = std::collections::HashSet::new();
            let mut org_names: Vec<String> = Vec::new();
            for (index, cached) in &self.account_snapshots {
                let org = self
                    .config
                    .accounts
                    .get(*index)
                    .map(|account| account.org.trim())
                    .filter(|org| !org.is_empty());
                let org_key = org.map(str::to_ascii_lowercase);
                if let (Some(name), Some(key)) = (org, org_key.as_ref())
                    && seen_org_names.insert(key.clone())
                {
                    org_names.push(name.to_string());
                }
                if let Some(pool) = &cached.pool
                    && org_key
                        .as_ref()
                        .is_none_or(|key| seen_pool_orgs.insert(key.clone()))
                {
                    total_used += pool.used;
                    total_allotment += pool.allotment;
                    total_overage += pool.overage_cost();
                    if let Some(proj) = copilot_usage::compute_projection(pool, now) {
                        total_projected_credits += proj.projected_total;
                        total_est_overage += proj.projected_overage_cost;
                    }
                }
                if let Some(billing) = &cached.billing
                    && org_key
                        .as_ref()
                        .is_none_or(|key| seen_billing_orgs.insert(key.clone()))
                {
                    total_spend += billing.usage.net_cost;
                    if let Some(proj) = copilot_usage::budget::projected_spend(
                        billing.usage.net_cost,
                        billing.year,
                        billing.month,
                        billing.fetched_at,
                    ) {
                        total_projected_spend += proj;
                    }
                }
            }
            if total_allotment > 0 || total_spend > 0.0 || self.account_snapshots.len() > 1 {
                let pool_pct = if total_allotment > 0 {
                    ((total_used as f64 / total_allotment as f64) * 100.0).clamp(0.0, 100.0)
                } else {
                    0.0
                };
                let pool_bar_color = if pool_pct >= 90.0 {
                    danger
                } else if pool_pct >= 70.0 {
                    theme.warning
                } else {
                    theme.success
                };
                let summary_title = if total_allotment > 0 {
                    format!(
                        "Org Pool Summary · {total_used} / {total_allotment} credits ({pool_pct:.0}%)"
                    )
                } else {
                    "Accounts Summary".to_string()
                };
                view = view.child(
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(zpx(8.0))
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.secondary)
                        .child(
                            h_flex()
                                .flex_wrap()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .child(
                                    div()
                                        .id("copilot-usage-org-pool-summary")
                                        .role(gpui_kit::Role::Status)
                                        .aria_label(summary_title.clone())
                                        .test_support()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_size(zpx(12.0))
                                        .child(summary_title),
                                )
                                .children((!org_names.is_empty()).then(|| {
                                    div()
                                        .text_size(zpx(11.0))
                                        .text_color(muted)
                                        .child(format!("Orgs: {}", org_names.join(", ")))
                                })),
                        )
                        .children((total_allotment > 0).then(|| {
                            div()
                                .w_full()
                                .h(zpx(6.0))
                                .rounded_sm()
                                .bg(theme.muted)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative((pool_pct / 100.0) as f32))
                                        .bg(pool_bar_color),
                                )
                        }))
                        .child(
                            h_flex()
                                .flex_wrap()
                                .gap_3()
                                .text_size(zpx(11.0))
                                .child(format!("Total Used: {total_used}"))
                                .child(format!("Total Overage: ${total_overage:.2}"))
                                .child(format!("Total Spend: ${total_spend:.2}"))
                                .child(format!("Proj. Spend: ${total_projected_spend:.2}"))
                                .child(format!("Projected: {total_projected_credits}"))
                                .child(format!("Est. Overage: ${total_est_overage:.2}")),
                        ),
                );
            }
        }

        if self.config.accounts.is_empty() {
            view = view.child(div().text_color(muted).child(
                "Add GitHub accounts and choose their usage provider in Settings → Accounts.",
            ));
            // Support direct single-account rendering when live values are seeded without config accounts.
            if self.pool.is_some() || self.billing.is_some() {
                view = view.child(self.render_copilot_card(
                    UsageCardData {
                        card_index: 0,
                        account: None,
                        pool: self.pool.as_ref(),
                        billing: self.billing.as_ref(),
                        codex: None,
                        error: self.error.as_deref(),
                        fetched_at: None,
                        is_selected: true,
                        show_stale_fallback: false,
                    },
                    cx,
                ));
            }
            if self.codex.is_some() {
                view = view.child(self.render_codex_card(
                    UsageCardData {
                        card_index: 0,
                        account: None,
                        pool: None,
                        billing: None,
                        codex: self.codex.as_ref(),
                        error: self.error.as_deref(),
                        fetched_at: None,
                        is_selected: true,
                        show_stale_fallback: false,
                    },
                    cx,
                ));
            } else if self.error.is_some() && self.pool.is_none() && self.billing.is_none() {
                view = view.child(
                    div()
                        .text_color(danger)
                        .child(self.error.clone().unwrap_or_default()),
                );
            }
        } else {
            // Responsive multi-account card grid rendering all configured Copilot and Codex accounts.
            let mut grid = h_flex().flex_wrap().items_start().gap_3();
            let first_codex = self.config.accounts.iter().position(|a| {
                self.config.effective_usage_provider(a) == Some(UsageProvider::Codex)
            });
            for (index, account) in self.config.accounts.iter().enumerate() {
                let is_selected = self.selected == index;
                let is_codex =
                    self.config.effective_usage_provider(account) == Some(UsageProvider::Codex);
                let cached = self.account_snapshots.get(&index);
                let pool = if is_selected {
                    self.pool
                        .as_ref()
                        .or_else(|| cached.and_then(|c| c.pool.as_ref()))
                } else {
                    cached.and_then(|c| c.pool.as_ref())
                };
                let billing = if is_selected {
                    self.billing
                        .as_ref()
                        .or_else(|| cached.and_then(|c| c.billing.as_ref()))
                } else {
                    cached.and_then(|c| c.billing.as_ref())
                };
                let codex = if is_selected {
                    self.codex
                        .as_ref()
                        .or_else(|| cached.and_then(|c| c.codex.as_ref()))
                } else {
                    cached.and_then(|c| c.codex.as_ref())
                };
                let card_error = if is_selected {
                    self.error
                        .as_deref()
                        .or_else(|| cached.and_then(|c| c.error.as_deref()))
                } else {
                    cached.and_then(|c| c.error.as_deref())
                };
                let fetched_at = cached.and_then(|c| c.fetched_at);
                let card_data = UsageCardData {
                    card_index: index,
                    account: Some(account),
                    pool,
                    billing,
                    codex,
                    error: card_error,
                    fetched_at,
                    is_selected,
                    show_stale_fallback: first_codex == Some(index),
                };
                let card = if is_codex {
                    self.render_codex_card(card_data, cx)
                } else {
                    self.render_copilot_card(card_data, cx)
                };
                grid = grid.child(card);
            }
            view = view.child(grid);
        }

        view = view
            .child(div().text_lg().child("Copilot billing history"))
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        div()
                            .w(zpx(100.0))
                            .child(Input::new(&self.year).disabled(self.busy)),
                    )
                    .child(
                        div()
                            .w(zpx(90.0))
                            .child(Input::new(&self.month).disabled(self.busy)),
                    )
                    .child(
                        Button::new("copilot-usage-history-load")
                            .label("Load period")
                            .disabled(self.busy || self.account().is_none())
                            .on_click(cx.listener(|this, _, _, cx| this.load_history(false, cx))),
                    )
                    .child(
                        Button::new("copilot-usage-history-older")
                            .label("Older snapshots")
                            .disabled(
                                self.busy || self.history.as_ref().is_none_or(|page| page.is_done),
                            )
                            .on_click(cx.listener(|this, _, _, cx| this.load_history(true, cx))),
                    ),
            );
        if let Some((year, month)) = self.history_period {
            view = view.child(
                div()
                    .text_color(muted)
                    .child(format!("Showing {year}-{month:02}")),
            );
        }
        if let Some(history) = &self.history {
            if history.page.is_empty() {
                view =
                    view.child("No billing snapshots were recorded for this account and period.");
            }
            for row in &history.page {
                let time = Timestamp::from_millisecond(row.snapshot_at as i64)
                    .map(|date| date.strftime("%Y-%m-%d %H:%M UTC").to_string())
                    .unwrap_or_else(|_| "Unknown date".into());
                view=view.child(format!("{time} · {:.0} credits · Gross ${:.2} · Discount ${:.2} · Net ${:.2} · Spend ${:.2} · {:.0} seats · Budget {}",row.premium_requests,row.gross_cost,row.discount,row.net_cost,row.spent,row.business_seats + 0.0,row.budget_amount.map(|amount|format!("${amount:.2}")).unwrap_or_else(||"unavailable".into())));
            }
        }
        if let Some(error) = &self.history_error {
            view = view.child(div().text_color(danger).child(error.clone()));
        }
        view.child(self.enterprise.clone())
    }
}
