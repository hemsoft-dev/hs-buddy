//! Electron's Re-review (prReviewEvents.ts `buildReReviewPrompt`) on top of
//! the PR's captured review.
//!
//! Electron's assistant fetches the commits after the last reviewed SHA with
//! its tools. Native turns have none, and the captured review carries the
//! whole PR's patch, so a scoped re-review also carries GitHub's diff from
//! the reviewed SHA to the captured head, labelled as the changes since the
//! last review. The capture itself (`copilot_review::capture`) is unchanged:
//! these records follow its records under the same context bound.
//!
//! When that diff cannot be read, or the reviewed commit is no longer an
//! ancestor of the head, the re-review falls back to Electron's unscoped
//! prompt and says why, so the model is never asked to isolate changes it
//! cannot see.
use buddy_core::copilot_review::CapturedReview;
use buddy_core::github::{ApiRequest, GitHubClient, GitHubError, PullRef};
use serde_json::{Value, json};

/// `copilot_review`'s bound on the captured context, which leaves room for
/// the chat wrapper and the review instructions.
const LIMIT: usize = 255 * 1024;
/// GitHub's compare lists at most 300 files; a full list is incomplete.
const COMPARE_FILES: usize = 300;

/// A re-review hand-off: the newest run's reviewed head, if it recorded one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReReview {
    pub reviewed_head: Option<String>,
}

/// prReviewEvents.ts `buildReReviewPrompt`, with the PR's address as
/// Electron's `pr.url`.
pub(crate) fn prompt(pull: &PullRef, reviewed_head: Option<&str>) -> String {
    let url = pull.web_url();
    match reviewed_head {
        Some(head) => format!(
            "Please re-review {url}. Focus only on changes introduced after commit {head}. Prioritize unresolved or outdated review conversations and verify whether prior findings are addressed."
        ),
        None => format!(
            "Please do a targeted re-review on {url}. Focus on newly pushed commits and unresolved review conversations."
        ),
    }
}

/// The captured review, its instructions, and the notice to show when the
/// scoped re-review fell back to the unscoped one.
pub(crate) struct Scoped {
    pub review: CapturedReview,
    pub instructions: String,
    pub notice: Option<String>,
}

fn full_sha(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn push(prompt: &mut String, value: &Value) -> Result<(), &'static str> {
    let line = serde_json::to_string(value).map_err(|_| "it could not be encoded")?;
    if line.len().saturating_add(1) > LIMIT.saturating_sub(prompt.len()) {
        return Err("the changes since the last review exceed the bounded review context");
    }
    prompt.push('\n');
    prompt.push_str(&line);
    Ok(())
}

/// Invariant C1: a scoped re-review is offered only when the model can see
/// every change in the range: each file has its patch, or is a pure rename
/// or copy (status `renamed` or `copied`, a previous path, and no added,
/// deleted or changed line). Any other file without a patch makes the range
/// unusable and the re-review falls back to Electron's unscoped prompt: a
/// binary file, a file too large to diff, one whose patch GitHub omitted,
/// and a `changed` entry (a mode-only change, whose old and new mode the
/// compare does not give). GitHub's compare reports no file modes, so a
/// rename is taken as pure only when GitHub lists it without a patch and
/// with no line changed.
fn covered(file: &Value) -> bool {
    if file["patch"].is_string() {
        return true;
    }
    let unchanged = ["additions", "deletions", "changes"]
        .iter()
        .all(|field| file[*field].as_u64() == Some(0));
    matches!(file["status"].as_str(), Some("renamed" | "copied"))
        && file["previous_filename"].is_string()
        && unchanged
}

/// GitHub's diff from `reviewed` to `head`, appended to a copy of `prompt`.
async fn changes_since(
    client: &GitHubClient,
    pull: &PullRef,
    reviewed: &str,
    head: &str,
    prompt: &str,
) -> Result<String, String> {
    let path = format!(
        "{}/compare/{reviewed}...{head}?per_page=100",
        pull.repository.api_path()
    );
    let body = match client.request(ApiRequest::get(path), true).await {
        Ok(response) => response.value.body,
        Err(GitHubError::NotFound | GitHubError::Rejected) => {
            return Err("the last reviewed commit is no longer available on GitHub".into());
        }
        Err(_) => return Err("GitHub's diff since the last review could not be read".into()),
    };
    let status = body["status"].as_str().unwrap_or("");
    if !matches!(status, "ahead" | "identical") {
        return Err(
            "the last reviewed commit is no longer in this pull request's history, as after a force-push"
                .into(),
        );
    }
    let files = body["files"]
        .as_array()
        .ok_or("GitHub's diff since the last review could not be read")?;
    if files.len() >= COMPARE_FILES {
        return Err("too many files changed since the last review to capture them".into());
    }
    let missing = files.iter().filter(|file| !covered(file)).count();
    if missing > 0 {
        return Err(if missing == 1 {
            "1 changed file has no patch in GitHub's diff since the last review".into()
        } else {
            format!("{missing} changed files have no patch in GitHub's diff since the last review")
        });
    }
    let mut scoped = prompt.to_string();
    push(
        &mut scoped,
        &json!({
            "kind": "changesSinceLastReview",
            "base": reviewed,
            "head": head,
            "aheadBy": body["ahead_by"],
            "files": files.len(),
            "note": "The changedSinceLastReview records below are GitHub's diff from the last reviewed commit (base) to the captured head: the changes since the last review. The file records above are the whole pull request.",
        }),
    )?;
    for file in files {
        let path = file["filename"]
            .as_str()
            .ok_or("GitHub's diff since the last review could not be read")?;
        push(
            &mut scoped,
            &json!({
                "kind": "changedSinceLastReview",
                "path": path,
                "previousPath": file["previous_filename"],
                "status": file["status"],
                "patch": file["patch"],
                "additions": file["additions"],
                "deletions": file["deletions"],
            }),
        )?;
    }
    Ok(scoped)
}

/// The re-review for `review`: scoped to the changes after the reviewed
/// head, with their diff, or Electron's unscoped prompt and why.
pub(crate) async fn scope(
    client: &GitHubClient,
    pull: &PullRef,
    mut review: CapturedReview,
    re_review: &ReReview,
) -> Scoped {
    let Some(reviewed) = re_review.reviewed_head.as_deref() else {
        return Scoped {
            review,
            instructions: prompt(pull, None),
            notice: None,
        };
    };
    let head = review.snapshot.context.head.clone();
    let scoped = if full_sha(reviewed) && full_sha(&head) {
        changes_since(client, pull, reviewed, &head, &review.prompt).await
    } else {
        Err("the last reviewed commit is not a full commit SHA".into())
    };
    match scoped {
        Ok(prompt_with_changes) => {
            review.prompt = prompt_with_changes;
            Scoped {
                review,
                instructions: prompt(pull, Some(reviewed)),
                notice: None,
            }
        }
        Err(reason) => Scoped {
            review,
            instructions: prompt(pull, None),
            notice: Some(format!("Re-reviewing the whole pull request: {reason}.")),
        },
    }
}

#[cfg(test)]
#[path = "chat_review_since_tests.rs"]
mod tests;
