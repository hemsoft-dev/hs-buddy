//! The incumbent Convex bookmark and view-preference contracts.
use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use super::{BookmarkTarget, PrMode, RepositoryRef, ViewMode};
use crate::config::AppConfig;
use crate::settings_backend::{BackendError, connect, result_json};
use crate::view_modes;

const TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, Deserialize)]
pub struct Bookmark {
    #[serde(rename = "_id")]
    pub id: String,
    pub owner: String,
    pub repo: String,
    pub folder: String,
}

impl Bookmark {
    pub fn target(&self) -> Result<RepositoryRef, super::GitHubError> {
        RepositoryRef::new(&self.owner, &self.repo)
    }

    /// Match a bookmark by exact-case `owner`/`repo` first, falling back to a
    /// unique case-insensitive `RepositoryRef` match for legacy lowercase rows.
    pub fn find_match<'a>(
        bookmarks: &'a [Bookmark],
        target: &RepositoryRef,
        exact_owner: &str,
        exact_repo: &str,
    ) -> Option<&'a Bookmark> {
        bookmarks
            .iter()
            .find(|item| item.owner == exact_owner && item.repo == exact_repo)
            .or_else(|| {
                let mut matches = bookmarks
                    .iter()
                    .filter(|item| item.target().ok().as_ref() == Some(target));
                let first = matches.next()?;
                if matches.next().is_none() {
                    Some(first)
                } else {
                    None
                }
            })
    }
}

/// Local state wins; a missing key may adopt the existing synced preference.
pub fn view_mode(config: &AppConfig, mode: PrMode) -> Option<ViewMode> {
    view_mode_for_key(config, &page_key(mode))
}

pub fn set_view_mode(config: &mut AppConfig, mode: PrMode, view: ViewMode) {
    set_view_mode_for_key(config, &page_key(mode), view);
}

pub fn view_mode_for_key(config: &AppConfig, key: &str) -> Option<ViewMode> {
    view_modes::local(config, "github", key)
}

pub fn set_view_mode_for_key(config: &mut AppConfig, key: &str, view: ViewMode) {
    view_modes::set_local(config, "github", key, view);
}

pub fn page_key(mode: PrMode) -> String {
    format!("pr-list-{}", mode.key())
}

/// Electron's shared view-mode key for a repository's open and closed PR lists.
pub fn repo_pulls_page_key(owner: &str, repo: &str) -> String {
    format!("repo-prs-{owner}-{repo}")
}

/// Electron's shared view-mode key for a repository's open and closed issue lists.
pub fn repo_issues_page_key(owner: &str, repo: &str) -> String {
    format!("repo-issues-{owner}-{repo}")
}

pub async fn load_view_modes(url: &str) -> Result<BTreeMap<String, ViewMode>, BackendError> {
    view_modes::load(url).await
}

pub async fn save_view_mode(url: &str, mode: PrMode, view: ViewMode) -> Result<(), BackendError> {
    save_view_mode_for_key(url, &page_key(mode), view).await
}

pub async fn save_view_mode_for_key(
    url: &str,
    key: &str,
    view: ViewMode,
) -> Result<(), BackendError> {
    view_modes::save(url, key, view).await
}

pub async fn bookmarks(url: &str) -> Result<Vec<Bookmark>, BackendError> {
    let bookmarks: Vec<Bookmark> = serde_json::from_value(query(url, "repoBookmarks:list").await?)
        .map_err(|_| BackendError::InvalidSnapshot)?;
    if bookmarks
        .iter()
        .any(|item| item.id.is_empty() || item.target().is_err())
    {
        return Err(BackendError::InvalidSnapshot);
    }
    Ok(bookmarks)
}

pub struct BookmarkReceipt {
    pub stats_updated: bool,
}

pub async fn add_bookmark(
    url: &str,
    bookmark: &BookmarkTarget,
) -> Result<BookmarkReceipt, BackendError> {
    let result = mutate(
        url,
        "repoBookmarks:create",
        json!({
            "folder": bookmark.folder,
            "owner": bookmark.owner,
            "repo": bookmark.repo,
            "url": bookmark.url,
            "description": ""
        }),
    )
    .await?;
    if result["_id"].as_str().is_none_or(str::is_empty) || !result["inserted"].is_boolean() {
        return Err(BackendError::UnknownSaveResult);
    }
    // A statistics failure cannot undo the acknowledged bookmark or invite a retry.
    let stats_updated = !result["inserted"].as_bool().unwrap_or(false)
        || mutate(
            url,
            crate::stats::INCREMENT,
            crate::stats::increment(json!({"bookmarksCreated": 1})),
        )
        .await
        .is_ok();
    Ok(BookmarkReceipt { stats_updated })
}

pub async fn remove_bookmark(url: &str, id: &str) -> Result<(), BackendError> {
    if id.is_empty() {
        return Err(BackendError::InvalidSnapshot);
    }
    let result = mutate(url, "repoBookmarks:remove", json!({"id":id})).await?;
    if result.as_str() != Some(id) {
        return Err(BackendError::UnknownSaveResult);
    }
    Ok(())
}

pub(crate) async fn query(url: &str, function: &str) -> Result<Value, BackendError> {
    let mut client = connect(url).await?;
    let result = tokio::time::timeout(TIMEOUT, client.query(function, BTreeMap::new()))
        .await
        .map_err(|_| BackendError::Unavailable)?
        .map_err(|_| BackendError::Unavailable)?;
    result_json(result)
}

pub(crate) async fn mutate(
    url: &str,
    function: &str,
    arguments: Value,
) -> Result<Value, BackendError> {
    let args = arguments
        .as_object()
        .ok_or(BackendError::InvalidSnapshot)?
        .iter()
        .map(|(key, value)| {
            convex::Value::try_from(value.clone())
                .map(|value| (key.clone(), value))
                .map_err(|_| BackendError::InvalidSnapshot)
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut client = connect(url).await?;
    let result = tokio::time::timeout(TIMEOUT, client.mutation(function, args))
        .await
        .map_err(|_| BackendError::UnknownSaveResult)?
        .map_err(|_| BackendError::UnknownSaveResult)?;
    result_json(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_mode_edit_preserves_other_preferences() {
        let mut config = AppConfig::default();
        config.native.extra.insert(
            "github".into(),
            json!({"future":42,"viewModes":{"unrelated":"list"}}),
        );
        set_view_mode(&mut config, PrMode::MyPrs, ViewMode::List);
        assert_eq!(view_mode(&config, PrMode::MyPrs), Some(ViewMode::List));
        assert_eq!(config.native.extra["github"]["future"], 42);
        assert_eq!(
            config.native.extra["github"]["viewModes"]["unrelated"],
            "list"
        );
    }
}
