//! Connection-local read model. Missing or failed flags stay unclassified.
use buddy_core::tempo::{IssueId, JiraError, JiraIssue, Session};
use futures::future::join_all;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// Bounded concurrent Jira issue lookups when loading a Tempo range.
const METADATA_CONCURRENCY: usize = 8;

#[derive(Default)]
pub(super) struct Metadata {
    rows: HashMap<IssueId, JiraIssue>,
    pub classifications: HashMap<IssueId, Option<bool>>,
    pub failed: usize,
    pub first_problem: Option<JiraError>,
}
impl Metadata {
    pub async fn load(session: &Session) -> Self {
        Self::load_with_options(session, None, false).await
    }
    pub async fn load_fresh(session: &Session) -> Self {
        Self::load_with_options(session, None, true).await
    }
    pub async fn load_with_templates(
        session: &Session,
        templates: Option<&buddy_core::tempo::Templates>,
    ) -> Self {
        Self::load_with_options(session, templates, false).await
    }
    async fn load_with_options(
        session: &Session,
        templates: Option<&buddy_core::tempo::Templates>,
        force_fresh: bool,
    ) -> Self {
        let mut unique: HashSet<_> = session
            .snapshot()
            .summary
            .days
            .iter()
            .flat_map(|day| day.logged.worklogs.iter().filter_map(|row| row.issue))
            .collect();
        if let Some(templates) = templates {
            unique.extend(templates.rows().iter().filter_map(|row| row.issue));
        }
        let mut ids: Vec<_> = unique.into_iter().collect();
        ids.sort_by_key(|id| id.get());
        let deadline = Instant::now() + Duration::from_secs(120);
        Self::resolve_ids(ids, METADATA_CONCURRENCY, deadline, |id| async move {
            let summary = if force_fresh {
                session.issue_summary_fresh(id).await
            } else {
                session.issue_summary(id).await
            };
            summary.map(|s| (s.issue, s.capitalization))
        })
        .await
    }
    async fn resolve_ids<F, Fut>(
        ids: Vec<IssueId>,
        max_concurrency: usize,
        deadline: Instant,
        fetch: F,
    ) -> Self
    where
        F: Fn(IssueId) -> Fut,
        Fut: Future<Output = Result<(JiraIssue, Result<Option<bool>, JiraError>), JiraError>>,
    {
        let semaphore = Arc::new(Semaphore::new(max_concurrency.max(1)));
        let fetch = &fetch;
        let futures = ids.into_iter().map(|id| {
            let semaphore = semaphore.clone();
            async move {
                let permit = match deadline.checked_duration_since(Instant::now()) {
                    Some(remaining) => tokio::time::timeout(remaining, semaphore.acquire_owned())
                        .await
                        .ok()
                        .and_then(Result::ok),
                    None => None,
                };
                let Some(_permit) = permit else {
                    return (id, Err(JiraError::Unavailable));
                };
                let summary = match deadline.checked_duration_since(Instant::now()) {
                    Some(remaining) => tokio::time::timeout(remaining, fetch(id))
                        .await
                        .unwrap_or(Err(JiraError::Unavailable)),
                    None => Err(JiraError::Unavailable),
                };
                (id, summary)
            }
        });
        let resolved = join_all(futures).await;
        let mut result = Self::default();
        for (id, summary) in resolved {
            let value = match summary {
                Ok((issue, capitalization)) => {
                    result.rows.insert(id, issue);
                    capitalization
                }
                Err(error) => Err(error),
            };
            match value {
                Ok(flag) => {
                    result.classifications.insert(id, flag);
                }
                Err(error) => {
                    result.classifications.insert(id, None);
                    result.failed += 1;
                    result.first_problem.get_or_insert(error);
                }
            }
        }
        result
    }
    pub fn label(&self, id: Option<IssueId>) -> String {
        match id {
            Some(id) => self
                .rows
                .get(&id)
                .map(|row| row.key.clone())
                .unwrap_or_else(|| format!("Issue {}", id.get())),
            None => "Issue unavailable".into(),
        }
    }
    /// Electron's `capexMap[issueKey]`: only a confirmed CapEx flag marks the
    /// grid. Non-CapEx, unclassified and failed lookups look the same there.
    pub fn is_capex(&self, id: Option<IssueId>) -> bool {
        id.and_then(|id| self.classifications.get(&id).copied().flatten()) == Some(true)
    }
    pub fn summary(&self, id: Option<IssueId>) -> Option<&str> {
        id.and_then(|id| self.rows.get(&id))
            .and_then(|row| row.summary.as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_confirmed_capex_flag_marks_the_grid() {
        let id = |value| IssueId::parse(value).unwrap();
        let mut metadata = Metadata::default();
        metadata.classifications.insert(id(1), Some(true));
        metadata.classifications.insert(id(2), Some(false));
        // A failed or unresolved lookup is unclassified, not CapEx.
        metadata.classifications.insert(id(3), None);
        assert!(metadata.is_capex(Some(id(1))));
        assert!(!metadata.is_capex(Some(id(2))));
        assert!(!metadata.is_capex(Some(id(3))));
        assert!(!metadata.is_capex(Some(id(4))));
        assert!(!metadata.is_capex(None));
    }

    #[test]
    fn resolves_metadata_concurrently_with_bounded_parallelism() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let ids: Vec<_> = (1..=10).map(|n| IssueId::parse(n).unwrap()).collect();

        let metadata = rt.block_on(Metadata::resolve_ids(
            ids,
            4,
            Instant::now() + Duration::from_secs(10),
            |id| {
                let active = active.clone();
                let peak = peak.clone();
                async move {
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(25)).await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    if id.get() == 7 {
                        Err(JiraError::Unavailable)
                    } else {
                        Ok((
                            JiraIssue {
                                id,
                                key: format!("TEST-{}", id.get()),
                                summary: Some(format!("Summary {}", id.get())),
                            },
                            Ok(Some(id.get() % 2 == 0)),
                        ))
                    }
                }
            },
        ));

        let observed_peak = peak.load(Ordering::SeqCst);
        assert!(
            observed_peak > 1 && observed_peak <= 4,
            "expected bounded parallelism in 2..=4, got {observed_peak}"
        );
        assert_eq!(metadata.failed, 1);
        assert!(metadata.first_problem.is_some());
        assert_eq!(metadata.label(Some(IssueId::parse(2).unwrap())), "TEST-2");
        assert!(metadata.is_capex(Some(IssueId::parse(2).unwrap())));
        assert!(!metadata.is_capex(Some(IssueId::parse(3).unwrap())));
        assert!(!metadata.is_capex(Some(IssueId::parse(7).unwrap())));
    }
}
