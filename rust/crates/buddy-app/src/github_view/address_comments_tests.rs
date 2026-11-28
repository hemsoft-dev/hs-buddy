use super::*;
use buddy_core::github::{
    AccountScope, ApiRequest, ApiResponse, GitHubClients, RepositoryRef, Transport,
};
use std::sync::{Arc, Mutex};

fn pull() -> PullRef {
    PullRef::new(RepositoryRef::parse("fixture-org/native-demo").unwrap(), 8).unwrap()
}

/// Electron's `buildAddressCommentsPrompt` output for the same PR,
/// copied from assistantPrompts.ts:8.
#[test]
fn the_prompt_is_electrons_word_for_word() {
    assert_eq!(
        prompt(&pull()),
        "Address the unresolved review comments on PR #8 in fixture-org/native-demo (https://github.com/fixture-org/native-demo/pull/8).\n\
         \n\
         For each unresolved review thread:\n\
         1. Fetch the thread and understand what the reviewer is asking for.\n\
         2. Implement the requested change in the codebase.\n\
         3. Reply to the thread with a brief summary of what you changed (e.g., \"Fixed — replaced X with Y in `file.ts`.\").\n\
         4. Mark the thread as resolved.\n\
         \n\
         After addressing all threads, push the changes and confirm the final status."
    );
}

/// One review thread: its first `inline` comments come with the thread
/// page, the rest from one comment page.
struct Thread {
    id: &'static str,
    resolved: bool,
    bodies: Vec<String>,
    inline: usize,
}

fn thread(id: &'static str, resolved: bool, bodies: &[&str]) -> Thread {
    Thread {
        id,
        resolved,
        bodies: bodies.iter().map(|body| body.to_string()).collect(),
        inline: bodies.len(),
    }
}

/// GitHub's thread pages, in order, answered by their cursor; each read is
/// recorded and the read numbered `fail` (from one) fails.
struct Pages {
    pages: Vec<Vec<Thread>>,
    fail: Option<usize>,
    reads: Mutex<Vec<String>>,
}

fn comment(thread: &str, index: usize, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": format!("{thread}_{index}"), "body": body,
        "createdAt": "2026-10-15T12:00:00Z", "updatedAt": "2026-10-15T12:00:00Z",
        "url": null, "diffHunk": format!("@@ hunk of {thread} {index} @@"),
        "author": {"login": "fixture-reviewer"}, "reactionGroups": []
    })
}

fn connection(nodes: Vec<serde_json::Value>, next: Option<String>) -> serde_json::Value {
    serde_json::json!({
        "pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
        "nodes": nodes,
    })
}

impl Pages {
    fn answer(&self, request: &ApiRequest) -> Result<serde_json::Value, GitHubError> {
        let body = request.body.as_ref().unwrap();
        let query = body["query"].as_str().unwrap();
        let after = body["variables"]["after"].as_str();
        let mut reads = self.reads.lock().unwrap();
        if query.contains("NativePullThreads(") {
            let index = after.map_or(0, |cursor| cursor[1..].parse().unwrap());
            reads.push(format!("threads page {index}"));
            if self.fail == Some(reads.len()) {
                return Err(GitHubError::Network);
            }
            let nodes = self.pages[index]
                .iter()
                .map(|thread| {
                    let inline = thread.bodies[..thread.inline]
                        .iter()
                        .enumerate()
                        .map(|(index, body)| comment(thread.id, index, body))
                        .collect();
                    let more =
                        (thread.inline < thread.bodies.len()).then(|| format!("c{}", thread.id));
                    serde_json::json!({
                        "id": thread.id, "isResolved": thread.resolved, "isOutdated": false,
                        "path": "src/lib.rs", "line": 4, "diffSide": "RIGHT",
                        "comments": connection(inline, more),
                    })
                })
                .collect();
            let next = (index + 1 < self.pages.len()).then(|| format!("p{}", index + 1));
            return Ok(serde_json::json!({"data": {"repository": {"pullRequest": {
                "reviewThreads": connection(nodes, next)
            }}}}));
        }
        assert!(query.contains("NativeThreadComments("), "{query}");
        let id = body["variables"]["id"].as_str().unwrap();
        reads.push(format!("comments of {id}"));
        if self.fail == Some(reads.len()) {
            return Err(GitHubError::Network);
        }
        let thread = self
            .pages
            .iter()
            .flatten()
            .find(|thread| thread.id == id)
            .unwrap();
        let rest = thread.bodies[thread.inline..]
            .iter()
            .enumerate()
            .map(|(index, body)| comment(thread.id, thread.inline + index, body))
            .collect();
        Ok(serde_json::json!({"data": {"node": {
            "pullRequest": {"number": 8, "repository": {"nameWithOwner": "fixture-org/native-demo"}},
            "comments": connection(rest, None),
        }}}))
    }
}

impl Transport for Pages {
    fn request<'a>(
        &'a self,
        _: &'a AccountScope,
        request: ApiRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
    > {
        let answer = self.answer(&request);
        Box::pin(async move {
            Ok(ApiResponse {
                status: 200,
                headers: Default::default(),
                body: answer?,
            })
        })
    }
}

fn read_pages(
    pages: Vec<Vec<Thread>>,
    fail: Option<usize>,
) -> (Result<Option<Unresolved>, GitHubError>, Vec<String>) {
    let transport = Arc::new(Pages {
        pages,
        fail,
        reads: Mutex::default(),
    });
    let client = GitHubClients::with_transport(transport.clone())
        .for_account(AccountScope::new("First", "team").unwrap());
    let result = futures::executor::block_on(read(client, pull()));
    let reads = transport.reads.lock().unwrap().clone();
    (result, reads)
}

fn records(context: &str) -> Vec<serde_json::Value> {
    assert!(context.starts_with(PREAMBLE));
    context
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str(line).expect("no record is cut"))
        .collect()
}

#[test]
fn only_unresolved_threads_are_read_with_every_comment() {
    let mut paged = thread("PRRT_b", false, &["First ask", "Second reply"]);
    paged.inline = 1;
    let (result, reads) = read_pages(
        vec![
            vec![thread("PRRT_a", true, &["RESOLVEDTEXT"]), paged],
            vec![thread("PRRT_c", false, &["Third ask"])],
        ],
        None,
    );
    let unresolved = result.unwrap().unwrap();
    assert_eq!(unresolved.label(), "2 unresolved review threads");
    assert!(unresolved.context.contains("this assistant has no tools"));
    assert!(!unresolved.context.contains("RESOLVEDTEXT"));
    let records = records(&unresolved.context);
    assert_eq!(records.len(), 5, "{records:?}");
    assert_eq!(records[0]["kind"], "thread");
    assert_eq!(records[0]["path"], "src/lib.rs");
    assert_eq!(records[1]["body"], "First ask");
    // The thread's code is the first comment's hunk; replies leave it out.
    assert_eq!(records[1]["diffHunk"], "@@ hunk of PRRT_b 0 @@");
    assert_eq!(records[2]["body"], "Second reply");
    assert!(records[2]["diffHunk"].is_null());
    assert_eq!(records[4]["body"], "Third ask");
    assert_eq!(
        reads,
        ["threads page 0", "comments of PRRT_b", "threads page 1"],
        "a resolved thread's comments are never fetched"
    );
    // All resolved: nothing to send.
    let (result, _) = read_pages(vec![vec![thread("PRRT_a", true, &["Done"])]], None);
    assert_eq!(result.unwrap(), None);
}

#[test]
fn reading_stops_at_the_budget_and_counts_what_was_left_out() {
    let long = "x".repeat(40 * 1024);
    // The third thread's comments would be fetched page by page; its
    // inline comment already outgrows the room left, so they are not.
    let mut third = thread("PRRT_3", false, &[&long, "never fetched"]);
    third.inline = 1;
    let (result, reads) = read_pages(
        vec![
            vec![
                thread("PRRT_1", false, &[&long]),
                thread("PRRT_2", false, &[&long]),
                third,
                thread("PRRT_4", false, &["short"]),
            ],
            vec![thread("PRRT_5", false, &["never read"])],
        ],
        None,
    );
    assert_eq!(
        reads,
        ["threads page 0"],
        "nothing is fetched past the budget"
    );
    let unresolved = result.unwrap().unwrap();
    assert!(unresolved.context.len() <= CONTEXT_LIMIT + 300);
    assert_eq!(unresolved.label(), "4 or more unresolved review threads");
    let records = records(&unresolved.context);
    assert_eq!(records.iter().filter(|r| r["kind"] == "thread").count(), 2);
    let last = records.last().unwrap();
    assert_eq!(last["kind"], "omitted");
    assert_eq!(last["threads"], 2);
    assert_eq!(last["moreThreadsNotRead"], true);
    assert_eq!(last["readFailed"], false);
}

#[test]
fn a_later_failed_read_keeps_what_was_read() {
    // The second thread page fails.
    let (result, reads) = read_pages(
        vec![
            vec![thread("PRRT_1", false, &["Please rename"])],
            vec![thread("PRRT_2", false, &["Lost"])],
        ],
        Some(2),
    );
    assert_eq!(reads, ["threads page 0", "threads page 1"]);
    let unresolved = result.unwrap().unwrap();
    assert_eq!(unresolved.label(), "1 or more unresolved review threads");
    let records = records(&unresolved.context);
    assert_eq!(records[1]["body"], "Please rename");
    let last = records.last().unwrap();
    assert_eq!(last["kind"], "omitted");
    assert_eq!(last["readFailed"], true);
    assert_eq!(last["moreThreadsNotRead"], true);
    // A thread whose comment page fails is left out, and nothing more is read.
    let mut paged = thread("PRRT_2", false, &["Seen", "Lost"]);
    paged.inline = 1;
    let (result, reads) = read_pages(
        vec![
            vec![thread("PRRT_1", false, &["Kept"]), paged],
            vec![thread("PRRT_3", false, &["Unread"])],
        ],
        Some(2),
    );
    assert_eq!(reads, ["threads page 0", "comments of PRRT_2"]);
    let unresolved = result.unwrap().unwrap();
    assert_eq!(unresolved.label(), "2 or more unresolved review threads");
    let records = records(&unresolved.context);
    assert_eq!(records[1]["body"], "Kept");
    assert!(!unresolved.context.contains("Seen"));
    assert_eq!(records.last().unwrap()["threads"], 1);
}

#[test]
fn a_failure_with_nothing_usable_is_the_failure() {
    let (result, _) = read_pages(vec![vec![thread("PRRT_1", false, &["x"])]], Some(1));
    assert_eq!(
        result.unwrap_err().to_string(),
        GitHubError::Network.to_string()
    );
    let mut paged = thread("PRRT_1", false, &["Seen", "Lost"]);
    paged.inline = 1;
    let (result, _) = read_pages(vec![vec![paged]], Some(2));
    assert_eq!(
        result.unwrap_err().to_string(),
        GitHubError::Network.to_string()
    );
}
