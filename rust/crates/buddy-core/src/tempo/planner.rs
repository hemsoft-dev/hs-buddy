//! Read-only worker ownership. Publish a range only after all reads succeed.
//! Calendar dates come from the caller and service, never the host timezone.
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use super::{
    AccountId, Client, DateRange, Error, JiraClient, JiraError, TimesheetSummary, TransportError,
    summarize,
};

pub(super) const RANGE_READ_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlannerError {
    InvalidProfile,
    ChangedIdentity,
    Jira(JiraError),
    Tempo(TransportError),
    Domain(Error),
}
impl std::fmt::Display for PlannerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidProfile => f.write_str("The Tempo configuration profile is unavailable. The existing timesheet is retained."),
            Self::ChangedIdentity => f.write_str("The Jira account or timezone changed. Reconnect before loading another range. The existing timesheet is retained."),
            Self::Jira(error) => error.fmt(f),
            Self::Tempo(error) => error.fmt(f),
            Self::Domain(error) => error.fmt(f),
        }
    }
}
impl std::error::Error for PlannerError {}
impl From<JiraError> for PlannerError {
    fn from(value: JiraError) -> Self {
        Self::Jira(value)
    }
}
impl From<TransportError> for PlannerError {
    fn from(value: TransportError) -> Self {
        Self::Tempo(value)
    }
}
impl From<Error> for PlannerError {
    fn from(value: Error) -> Self {
        Self::Domain(value)
    }
}

/// No Debug or mutable access. Missing timezone metadata stays missing; callers
/// must resolve service calendar rules before deriving clock-based navigation.
pub struct Snapshot {
    pub account: AccountId,
    pub time_zone: Option<String>,
    pub range: DateRange,
    pub summary: TimesheetSummary,
    pub read_at: Timestamp,
    profile: String,
}
impl Snapshot {
    pub fn configuration_profile(&self) -> &str {
        &self.profile
    }
}

enum RangeSelection {
    Explicit(DateRange),
    CurrentMonth,
}

struct Connection {
    tempo: Arc<Client>,
    jira: Arc<JiraClient>,
    profile: String,
    cache: Option<Arc<crate::data_cache::DataCache>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct CachedJiraProfile {
    account_id: String,
    time_zone: Option<String>,
}

impl Connection {
    async fn resolve_profile(&self, now_ms: i64) -> Result<(super::JiraProfile, bool), JiraError> {
        let scope = self.jira.cache_scope();
        let key = crate::data_cache::tempo_account_cache_key(&scope);
        match self.jira.myself().await {
            Ok(profile) => {
                if let Some(cache) = &self.cache {
                    let record = CachedJiraProfile {
                        account_id: profile.account.as_str().to_owned(),
                        time_zone: profile.time_zone.clone(),
                    };
                    let clear_gen = cache.clear_generation();
                    if let Some(write) = cache.put(clear_gen, &key, &record, now_ms) {
                        let _ = write.commit();
                    }
                }
                Ok((profile, false))
            }
            Err(JiraError::Authentication) => {
                if let Some(cache) = &self.cache {
                    cache.invalidate_tempo_scope_sync(&scope);
                }
                Err(JiraError::Authentication)
            }
            Err(error @ (JiraError::Unavailable | JiraError::RateLimited)) => {
                if let Some(cache) = &self.cache
                    && let Some(cached) = cache.get::<CachedJiraProfile>(&key, now_ms)
                    && let Ok(account) = AccountId::parse(&cached.data.account_id)
                {
                    return Ok((
                        super::JiraProfile {
                            account,
                            time_zone: cached.data.time_zone,
                        },
                        true,
                    ));
                }
                Err(error)
            }
            Err(error) => Err(error),
        }
    }

    async fn read(
        &self,
        selection: RangeSelection,
        read_at: Timestamp,
        previous: Option<&Snapshot>,
    ) -> Result<Snapshot, PlannerError> {
        let selection = match selection {
            RangeSelection::Explicit(range) => {
                RangeSelection::Explicit(DateRange::new(range.start, range.end)?)
            }
            RangeSelection::CurrentMonth => RangeSelection::CurrentMonth,
        };
        let now_ms = read_at.as_millisecond();
        tokio::time::timeout(RANGE_READ_TIMEOUT, async {
            let (before, from_cache) = self.resolve_profile(now_ms).await?;
            if previous.is_some_and(|old| {
                old.account != before.account
                    || old.time_zone != before.time_zone
                    || old.profile != self.profile
            }) {
                return Err(PlannerError::ChangedIdentity);
            }
            let range = match selection {
                RangeSelection::Explicit(range) => range,
                RangeSelection::CurrentMonth => {
                    super::AccountCalendar::from_zone(before.time_zone.as_deref())?
                        .current_month_at(read_at)?
                }
            };
            let rows = self.tempo.worklogs(before.account.clone(), range).await?;
            let schedules = self.tempo.schedule(before.account.clone(), range).await?;
            if !from_cache {
                let (after, _) = self.resolve_profile(now_ms).await?;
                if before.account != after.account || before.time_zone != after.time_zone {
                    return Err(PlannerError::ChangedIdentity);
                }
            }
            let summary = summarize(&rows, &before.account, range, &schedules)?;
            Ok(Snapshot {
                account: before.account,
                time_zone: before.time_zone,
                range,
                summary,
                read_at,
                profile: self.profile.clone(),
            })
        })
        .await
        .map_err(|_| PlannerError::Domain(Error::IncompleteRead))?
    }
}

/// Move this controller into one I/O worker and return it with the outcome.
/// A candidate connection never mutates an existing controller or credential.
/// This controller exposes no mutation, automatic refresh, or recovery resend.
pub struct Planner {
    connection: Connection,
    snapshot: Arc<Snapshot>,
}
impl Planner {
    pub async fn connect(
        config: &Path,
        tempo: Arc<Client>,
        jira: Arc<JiraClient>,
        range: DateRange,
        read_at: Timestamp,
    ) -> Result<Self, PlannerError> {
        Self::connect_selected(
            config,
            tempo,
            jira,
            RangeSelection::Explicit(range),
            read_at,
            None,
        )
        .await
    }
    pub async fn connect_current_month_at(
        config: &Path,
        tempo: Arc<Client>,
        jira: Arc<JiraClient>,
        read_at: Timestamp,
    ) -> Result<Self, PlannerError> {
        Self::connect_selected(
            config,
            tempo,
            jira,
            RangeSelection::CurrentMonth,
            read_at,
            None,
        )
        .await
    }
    pub async fn connect_current_month_with_cache(
        config: &Path,
        tempo: Arc<Client>,
        jira: Arc<JiraClient>,
        read_at: Timestamp,
        cache: Option<Arc<crate::data_cache::DataCache>>,
    ) -> Result<Self, PlannerError> {
        Self::connect_selected(
            config,
            tempo,
            jira,
            RangeSelection::CurrentMonth,
            read_at,
            cache,
        )
        .await
    }
    async fn connect_selected(
        config: &Path,
        tempo: Arc<Client>,
        jira: Arc<JiraClient>,
        range: RangeSelection,
        read_at: Timestamp,
        cache: Option<Arc<crate::data_cache::DataCache>>,
    ) -> Result<Self, PlannerError> {
        if !config.is_absolute() || config.file_name().is_none() {
            return Err(PlannerError::InvalidProfile);
        }
        let profile = crate::pollen_credentials::account_for_path(config)
            .map_err(|_| PlannerError::InvalidProfile)?;
        let connection = Connection {
            tempo,
            jira,
            profile,
            cache,
        };
        let snapshot = Arc::new(connection.read(range, read_at, None).await?);
        Ok(Self {
            connection,
            snapshot,
        })
    }
    pub fn snapshot(&self) -> &Arc<Snapshot> {
        &self.snapshot
    }
    pub async fn refresh(
        &mut self,
        range: DateRange,
        read_at: Timestamp,
    ) -> Result<(), PlannerError> {
        self.refresh_selected(RangeSelection::Explicit(range), read_at)
            .await
    }
    pub async fn refresh_current_month_at(
        &mut self,
        read_at: Timestamp,
    ) -> Result<(), PlannerError> {
        self.refresh_selected(RangeSelection::CurrentMonth, read_at)
            .await
    }
    async fn refresh_selected(
        &mut self,
        range: RangeSelection,
        read_at: Timestamp,
    ) -> Result<(), PlannerError> {
        let loaded = self
            .connection
            .read(range, read_at, Some(&self.snapshot))
            .await?;
        self.snapshot = Arc::new(loaded);
        Ok(())
    }
}

#[cfg(test)]
#[path = "planner_tests.rs"]
mod tests;
