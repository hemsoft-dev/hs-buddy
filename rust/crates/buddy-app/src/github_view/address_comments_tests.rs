use super::super::address_fixture::{Review, Thread, thread};
use super::*;
use buddy_core::github::{AccountScope, GitHubClients, RepositoryRef};
use std::sync::Arc;
use std::sync::atomic::AtomicU64;

fn pull() -> PullRef {
    PullRef::new(RepositoryRef::parse("team/private").unwrap(), 7).unwrap()
}

const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

/// Electron's `buildAddressCommentsPrompt` output for the same PR,
/// copied from assistantPrompts.ts:8.
#[test]
fn the_prompt_is_electrons_word_for_word() {
    let pull = PullRef::new(RepositoryRef::parse("fixture-org/native-demo").unwrap(), 8).unwrap();
    assert_eq!(
        prompt(&pull),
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

fn read_review(review: Review) -> (Result<Found, GitHubError>, Vec<String>) {
    let review = Arc::new(review);
    let client = GitHubClients::with_transport(review.clone())
        .for_account(AccountScope::new("First", "team").unwrap());
    let click = Click::new(&Arc::new(AtomicU64::new(0)));
    let result = futures::executor::block_on(read(client, pull(), HEAD.into(), click));
    (result, review.reads())
}

fn threads(result: Result<Found, GitHubError>) -> Unresolved {
    match result {
        Ok(Found::Threads(unresolved)) => unresolved,
        other => panic!("unexpected {other:?}"),
    }
}

/// The records after the preamble line.
fn parsed(context: &str) -> Vec<serde_json::Value> {
    assert!(context.starts_with(PREAMBLE));
    context
        .lines()
        .skip(1)
        .map(|line| serde_json::from_str(line).expect("no record is cut"))
        .collect()
}

fn at(path: &'static str, mut thread: Thread) -> Thread {
    thread.path = path;
    thread
}

#[test]
fn resolved_threads_comments_are_never_requested() {
    let mut paged = at(
        "src/b.rs",
        thread("PRRT_b", false, &["First ask", "Second reply"]),
    );
    paged.page = 1;
    let (result, reads) = read_review(Review::new(vec![
        vec![thread("PRRT_a", true, &["RESOLVEDTEXT"]), paged],
        vec![at("src/c.rs", thread("PRRT_c", false, &["Third ask"]))],
    ]));
    // Phase one reads every thread's state; phase two only unresolved
    // threads' comments, page by page.
    assert_eq!(
        reads,
        [
            "threads page 0",
            "threads page 1",
            "comments of PRRT_b page 0",
            "comments of PRRT_b page 1",
            "comments of PRRT_c page 0"
        ]
    );
    let unresolved = threads(result);
    assert_eq!(
        unresolved.label(),
        "2 unresolved review threads (src/b.rs, src/c.rs)"
    );
    assert!(unresolved.context.contains("this assistant has no tools"));
    assert!(!unresolved.context.contains("RESOLVEDTEXT"));
    let records = parsed(&unresolved.context);
    assert_eq!(records[0]["kind"], "pull");
    assert_eq!(records[0]["number"], 7);
    assert_eq!(records[0]["head"], HEAD);
    assert_eq!(records[1]["kind"], "thread");
    assert_eq!(records[1]["path"], "src/b.rs");
    assert_eq!(records[2]["body"], "First ask");
    // The thread's code is the first comment's hunk; replies leave it out.
    assert_eq!(records[2]["diffHunk"], "@@ hunk of PRRT_b 0 @@");
    assert_eq!(records[3]["body"], "Second reply");
    assert!(records[3]["diffHunk"].is_null());
    assert_eq!(records[5]["body"], "Third ask");
    assert_eq!(records.len(), 6);
    // All resolved: nothing, and no comment is read.
    let (result, reads) = read_review(Review::new(vec![vec![thread("PRRT_a", true, &["Done"])]]));
    assert_eq!(result.unwrap(), Found::Nothing);
    assert_eq!(reads, ["threads page 0"]);
}

#[test]
fn a_thread_too_large_for_the_room_left_is_skipped_and_later_ones_still_fit() {
    let long = "x".repeat(40 * 1024);
    let mut third = thread("PRRT_3", false, &[&long, "never fetched"]);
    third.page = 1;
    let (result, reads) = read_review(Review::new(vec![vec![
        thread("PRRT_1", false, &[&long]),
        thread("PRRT_2", false, &[&long]),
        third,
        thread("PRRT_4", false, &["short"]),
    ]]));
    // The third thread outgrows the room left with its first page, so its
    // second page is never requested; the fourth still fits and is read.
    assert_eq!(
        reads,
        [
            "threads page 0",
            "comments of PRRT_1 page 0",
            "comments of PRRT_2 page 0",
            "comments of PRRT_3 page 0",
            "comments of PRRT_4 page 0"
        ]
    );
    let unresolved = threads(result);
    assert!(unresolved.context.len() <= CONTEXT_LIMIT + 300);
    assert_eq!(
        unresolved.label(),
        "3 of 4 unresolved review threads (src/lib.rs)"
    );
    let records = parsed(&unresolved.context);
    assert_eq!(records.iter().filter(|r| r["kind"] == "thread").count(), 3);
    assert!(unresolved.context.contains("short"));
    let last = records.last().unwrap();
    assert_eq!(last["kind"], "omitted");
    assert_eq!(last["threads"], 1);
    assert_eq!(last["readFailed"], false);
}

#[test]
fn once_the_budget_is_used_no_further_request_is_made() {
    let fill = "x".repeat(CONTEXT_LIMIT - 900);
    let (result, reads) = read_review(Review::new(vec![vec![
        thread("PRRT_1", false, &[&fill]),
        thread("PRRT_2", false, &["short"]),
        thread("PRRT_3", false, &["short"]),
    ]]));
    // After the first, less than a record's room is left.
    assert_eq!(reads, ["threads page 0", "comments of PRRT_1 page 0"]);
    let unresolved = threads(result);
    assert_eq!(
        unresolved.label(),
        "1 of 3 unresolved review threads (src/lib.rs)"
    );
}

/// A first thread too large for the budget is left out; a smaller second
/// one is still sent (J5 holds: something fits).
#[test]
fn a_first_thread_too_large_for_the_budget_is_left_out_and_the_next_is_sent() {
    let huge = "x".repeat(CONTEXT_LIMIT + 1);
    let (result, reads) = read_review(Review::new(vec![vec![
        thread("PRRT_1", false, &[&huge]),
        thread("PRRT_2", false, &["short"]),
    ]]));
    assert_eq!(
        reads,
        [
            "threads page 0",
            "comments of PRRT_1 page 0",
            "comments of PRRT_2 page 0"
        ]
    );
    let unresolved = threads(result);
    assert_eq!(
        unresolved.label(),
        "1 of 2 unresolved review threads (src/lib.rs)"
    );
    assert!(!unresolved.context.contains(&huge[..100]));
    let records = parsed(&unresolved.context);
    assert_eq!(records.last().unwrap()["threads"], 1);
}

/// J5: when not one unresolved thread fits, there is nothing to send.
#[test]
fn when_every_thread_is_too_large_nothing_is_sent() {
    let huge = "x".repeat(CONTEXT_LIMIT + 1);
    let (result, _) = read_review(Review::new(vec![vec![
        thread("PRRT_1", false, &[&huge]),
        thread("PRRT_2", false, &[&huge]),
    ]]));
    assert_eq!(result.unwrap(), Found::TooLarge { count: 2 });
}

#[test]
fn a_moved_head_sends_nothing() {
    let mut review = Review::new(vec![vec![thread("PRRT_1", false, &["x"])]]);
    review.head = "1111111111111111111111111111111111111111";
    let (result, reads) = read_review(review);
    assert_eq!(
        result.unwrap(),
        Found::HeadMoved {
            head: "1111111111111111111111111111111111111111".into()
        }
    );
    assert_eq!(
        reads,
        ["threads page 0"],
        "no comment is read for another head"
    );
}

/// J4: a click invalidated before the next request stops the read there.
#[test]
fn an_invalidated_click_makes_no_further_request() {
    let review = Arc::new(Review::new(vec![vec![thread("PRRT_1", false, &["x"])]]));
    let client = GitHubClients::with_transport(review.clone())
        .for_account(AccountScope::new("First", "team").unwrap());
    let generation = Arc::new(AtomicU64::new(0));
    let click = Click::new(&generation);
    generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let result = futures::executor::block_on(read(client, pull(), HEAD.into(), click));
    assert_eq!(result.unwrap(), Found::Stale);
    assert!(review.reads().is_empty());
}

#[test]
fn a_later_failed_read_keeps_what_was_read() {
    let mut paged = thread("PRRT_2", false, &["Seen", "Lost"]);
    paged.page = 1;
    let mut review = Review::new(vec![vec![
        thread("PRRT_1", false, &["Kept"]),
        paged,
        thread("PRRT_3", false, &["Unread"]),
    ]]);
    review.fail = Some(4);
    let (result, reads) = read_review(review);
    assert_eq!(
        reads,
        [
            "threads page 0",
            "comments of PRRT_1 page 0",
            "comments of PRRT_2 page 0",
            "comments of PRRT_2 page 1"
        ]
    );
    let unresolved = threads(result);
    assert_eq!(
        unresolved.label(),
        "1 of 3 unresolved review threads (src/lib.rs)"
    );
    let records = parsed(&unresolved.context);
    assert_eq!(records[2]["body"], "Kept");
    assert!(!unresolved.context.contains("Seen"));
    let last = records.last().unwrap();
    assert_eq!(last["threads"], 2);
    assert_eq!(last["readFailed"], true);
}

#[test]
fn a_failure_with_nothing_usable_is_the_failure() {
    // The thread states themselves.
    let mut review = Review::new(vec![
        vec![thread("PRRT_1", false, &["x"])],
        vec![thread("PRRT_2", false, &["y"])],
    ]);
    review.fail = Some(2);
    let (result, reads) = read_review(review);
    assert_eq!(
        result.unwrap_err().to_string(),
        GitHubError::Network.to_string()
    );
    assert_eq!(reads, ["threads page 0", "threads page 1"]);
    // The first thread's comments, before anything was kept.
    let mut review = Review::new(vec![vec![thread("PRRT_1", false, &["x"])]]);
    review.fail = Some(2);
    let (result, _) = read_review(review);
    assert_eq!(
        result.unwrap_err().to_string(),
        GitHubError::Network.to_string()
    );
}
