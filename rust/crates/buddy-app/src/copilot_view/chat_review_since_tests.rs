use super::*;
use buddy_core::copilot_backend::ReviewSnapshot;
use buddy_core::copilot_results::summaries::ThreadStats;
use buddy_core::copilot_runs::ReviewContext;
use buddy_core::github::{AccountScope, ApiResponse, GitHubClients, RepositoryRef, Transport};
use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";
const REVIEWED: &str = "1111111111111111111111111111111111111111";
const CAPTURED: &str = "Captured review records";

fn pull() -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), 7).unwrap()
}

fn captured() -> CapturedReview {
    CapturedReview {
        snapshot: ReviewSnapshot {
            account: "First".into(),
            context: ReviewContext {
                repository: "team/private".into(),
                pull_request: 7,
                head: HEAD.into(),
            },
            title: "Fixture review".into(),
            threads: ThreadStats {
                total: 0,
                unresolved: 0,
                outdated: 0,
            },
        },
        prompt: CAPTURED.into(),
    }
}

/// GitHub's compare for the range: its status code and body, and the paths
/// requested.
struct Compare {
    status: u16,
    body: Value,
    paths: Mutex<Vec<String>>,
}
impl Transport for Compare {
    fn request<'a>(
        &'a self,
        _: &'a AccountScope,
        request: ApiRequest,
    ) -> Pin<Box<dyn Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>> {
        Box::pin(async move {
            self.paths.lock().unwrap().push(request.path.clone());
            Ok(ApiResponse {
                status: self.status,
                headers: BTreeMap::new(),
                body: self.body.clone(),
            })
        })
    }
}

fn scoped(status: u16, body: Value, reviewed: Option<&str>) -> (Scoped, Vec<String>) {
    let transport = Arc::new(Compare {
        status,
        body,
        paths: Mutex::new(Vec::new()),
    });
    let client = GitHubClients::with_transport(transport.clone())
        .for_account(AccountScope::new("First", "team").unwrap());
    let result = futures::executor::block_on(scope(
        &client,
        &pull(),
        captured(),
        &ReReview {
            reviewed_head: reviewed.map(str::to_string),
        },
    ));
    let paths = transport.paths.lock().unwrap().clone();
    (result, paths)
}

fn file(name: &str, patch: &str) -> Value {
    json!({"filename":name,"status":"modified","patch":patch,"additions":1,"deletions":1})
}

#[test]
fn a_re_review_carries_the_diff_since_the_reviewed_head_labelled_as_such() {
    let body = json!({"status":"ahead","ahead_by":2,"files":[file("src/new.rs","@@ -1 +1 @@\n-old\n+new")]});
    let (result, paths) = scoped(200, body, Some(REVIEWED));
    // Exactly the range from the reviewed commit to the captured head.
    assert_eq!(
        paths,
        [format!(
            "/repos/team/private/compare/{REVIEWED}...{HEAD}?per_page=100"
        )]
    );
    assert_eq!(result.instructions, prompt(&pull(), Some(REVIEWED)));
    assert!(result.notice.is_none());
    let mut lines = result.review.prompt.lines();
    // The captured records stay first and unchanged.
    assert_eq!(lines.next(), Some(CAPTURED));
    let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(header["kind"], "changesSinceLastReview");
    assert_eq!(
        (header["base"].as_str(), header["head"].as_str()),
        (Some(REVIEWED), Some(HEAD))
    );
    assert!(
        header["note"]
            .as_str()
            .unwrap()
            .contains("the changes since the last review")
    );
    let changed: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(changed["kind"], "changedSinceLastReview");
    assert_eq!(changed["path"], "src/new.rs");
    assert_eq!(changed["patch"], "@@ -1 +1 @@\n-old\n+new");
    assert!(lines.next().is_none());
}

#[test]
fn an_unreadable_range_falls_back_to_electrons_unscoped_re_review_and_says_why() {
    let many: Vec<Value> = (0..300)
        .map(|index| file(&format!("f{index}"), "x"))
        .collect();
    for (status, body, reviewed, reason) in [
        // A force-push left the reviewed commit outside the head's history.
        (
            200,
            json!({"status":"diverged","files":[]}),
            REVIEWED,
            "force-push",
        ),
        (
            200,
            json!({"status":"behind","files":[]}),
            REVIEWED,
            "force-push",
        ),
        // The reviewed commit is gone from GitHub.
        (
            404,
            json!({"message":"Not Found"}),
            REVIEWED,
            "no longer available",
        ),
        (
            422,
            json!({"message":"No common ancestor"}),
            REVIEWED,
            "no longer available",
        ),
        (
            500,
            json!({"message":"Server error"}),
            REVIEWED,
            "could not be read",
        ),
        // Too large for the bounded context, or GitHub's list is cut off.
        (
            200,
            json!({"status":"ahead","files":[file("big.rs", &"x".repeat(256 * 1024))]}),
            REVIEWED,
            "bounded review context",
        ),
        (
            200,
            json!({"status":"ahead","files":many}),
            REVIEWED,
            "too many files",
        ),
        // Not a commit SHA at all: nothing is requested.
        (
            200,
            json!({"status":"ahead","files":[]}),
            "not-a-sha",
            "full commit SHA",
        ),
    ] {
        let (result, paths) = scoped(status, body, Some(reviewed));
        assert_eq!(result.instructions, prompt(&pull(), None), "{reason}");
        assert_eq!(
            result.review.prompt, CAPTURED,
            "{reason}: the capture is unchanged"
        );
        let notice = result.notice.unwrap();
        assert!(
            notice.starts_with("Re-reviewing the whole pull request: "),
            "{reason}"
        );
        assert!(notice.contains(reason), "{reason}");
        assert_eq!(
            paths.len(),
            usize::from(reviewed != "not-a-sha"),
            "{reason}"
        );
    }
}

#[test]
fn without_a_reviewed_head_the_re_review_is_unscoped_and_reads_nothing() {
    let (result, paths) = scoped(200, json!({}), None);
    assert!(paths.is_empty());
    assert_eq!(result.instructions, prompt(&pull(), None));
    assert_eq!(result.review.prompt, CAPTURED);
    assert!(result.notice.is_none());
}

#[test]
fn the_prompts_are_electrons_word_for_word() {
    let url = pull().web_url();
    assert_eq!(
        prompt(&pull(), Some(REVIEWED)),
        format!(
            "Please re-review {url}. Focus only on changes introduced after commit {REVIEWED}. Prioritize unresolved or outdated review conversations and verify whether prior findings are addressed."
        )
    );
    assert_eq!(
        prompt(&pull(), None),
        format!(
            "Please do a targeted re-review on {url}. Focus on newly pushed commits and unresolved review conversations."
        )
    );
}

/// C1: a file GitHub lists without a patch makes the range unusable, so the
/// re-review is Electron's unscoped one and the notice counts those files.
#[test]
fn a_file_without_its_patch_makes_the_range_unusable() {
    let text = json!({"filename":"src/big.rs","status":"modified","additions":3,"deletions":1});
    let binary =
        json!({"filename":"assets/logo.png","status":"modified","additions":0,"deletions":0});
    let added = json!({"filename":"assets/new.bin","status":"added","additions":0,"deletions":0});
    for (files, reason) in [
        (
            vec![file("src/ok.rs", "@@ -1 +1 @@"), text.clone()],
            "1 changed file has no patch",
        ),
        (vec![binary.clone()], "1 changed file has no patch"),
        (vec![text, binary, added], "3 changed files have no patch"),
    ] {
        let (result, _) = scoped(200, json!({"status":"ahead","files":files}), Some(REVIEWED));
        assert_eq!(result.instructions, prompt(&pull(), None), "{reason}");
        assert_eq!(
            result.review.prompt, CAPTURED,
            "{reason}: the capture is unchanged"
        );
        let notice = result.notice.unwrap();
        assert!(notice.contains(reason), "{reason}");
        assert!(
            !notice.contains(".rs") && !notice.contains(".png"),
            "no file names"
        );
    }
}

/// C1: only a pure rename or copy needs no patch; a mode-only change
/// (GitHub's `changed`, without a patch) makes the range unusable, since the
/// reviewer cannot see what changed.
#[test]
fn only_a_pure_rename_or_copy_needs_no_patch() {
    let renamed = json!({"filename":"src/new_name.rs","previous_filename":"src/old_name.rs",
        "status":"renamed","additions":0,"deletions":0,"changes":0});
    let copied = json!({"filename":"src/copy.rs","previous_filename":"src/source.rs",
        "status":"copied","additions":0,"deletions":0,"changes":0});
    let (result, _) = scoped(
        200,
        json!({"status":"ahead","files":[renamed.clone(), copied, file("src/ok.rs", "@@ -1 +1 @@")]}),
        Some(REVIEWED),
    );
    assert!(result.notice.is_none());
    assert_eq!(result.instructions, prompt(&pull(), Some(REVIEWED)));
    assert_eq!(result.review.prompt.lines().count(), 1 + 1 + 3);
    let mode = json!({"filename":"scripts/run.sh","status":"changed","additions":0,"deletions":0,"changes":0});
    // A rename GitHub does not mark as unchanged, or without its old path.
    let mut edited = renamed.clone();
    edited["changes"] = json!(2);
    let mut pathless = renamed;
    pathless["previous_filename"] = Value::Null;
    for (unusable, case) in [
        (mode, "mode-only change"),
        (edited, "edited rename"),
        (pathless, "rename without its old path"),
    ] {
        let (result, _) = scoped(
            200,
            json!({"status":"ahead","files":[unusable, file("src/ok.rs", "@@ -1 +1 @@")]}),
            Some(REVIEWED),
        );
        assert_eq!(result.instructions, prompt(&pull(), None), "{case}");
        assert_eq!(result.review.prompt, CAPTURED, "{case}");
        assert!(
            result
                .notice
                .unwrap()
                .contains("1 changed file has no patch"),
            "{case}"
        );
    }
}
