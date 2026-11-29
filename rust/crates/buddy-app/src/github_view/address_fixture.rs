//! A pull request's review threads as GitHub serves Address Unresolved
//! Comments' two reads: the thread states, then one thread's comments.
use buddy_core::github::{AccountScope, ApiRequest, ApiResponse, GitHubError, Transport};
use futures::channel::oneshot;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// The head the fixture PR's list row shows.
pub(super) const HEAD: &str = "abcdef0123456789abcdef0123456789abcdef01";

pub(super) struct Thread {
    pub id: &'static str,
    pub resolved: bool,
    pub path: &'static str,
    pub bodies: Vec<String>,
    /// Comments per comment page.
    pub page: usize,
    /// Resolved after the thread states were read: phase two says so.
    pub resolved_later: bool,
    /// The most comments one response can hold before GitHub's response is
    /// too large; `None` for no limit.
    pub max_page: Option<usize>,
}

pub(super) fn thread(id: &'static str, resolved: bool, bodies: &[&str]) -> Thread {
    Thread {
        id,
        resolved,
        path: "src/lib.rs",
        bodies: bodies.iter().map(|body| body.to_string()).collect(),
        page: 100,
        resolved_later: false,
        max_page: None,
    }
}

/// Holds each read until the test releases it, oldest first.
#[derive(Default)]
pub(super) struct Gates(Mutex<VecDeque<oneshot::Sender<()>>>);

impl Gates {
    pub(super) fn hold(&self) -> oneshot::Receiver<()> {
        let (release, held) = oneshot::channel();
        self.0.lock().unwrap().push_back(release);
        held
    }

    /// Releases the oldest held read; false when none waits.
    pub(super) fn release(&self) -> bool {
        let next = self.0.lock().unwrap().pop_front();
        next.is_some_and(|release| release.send(()).is_ok())
    }

    pub(super) fn waiting(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// One pull request's threads, in pages of thread states. Each read is
/// logged ("threads page 0", "comments of PRRT_a page 0"); the read
/// numbered `fail` (from one) fails.
pub(super) struct Review {
    pub repository: &'static str,
    pub number: u64,
    /// The PR's current head, which both reads report.
    pub head: &'static str,
    pub pages: Vec<Vec<Thread>>,
    pub fail: Option<usize>,
    pub reads: Mutex<Vec<String>>,
    pub gates: Option<Arc<Gates>>,
}

impl Review {
    pub(super) fn new(pages: Vec<Vec<Thread>>) -> Self {
        Self {
            repository: "team/private",
            number: 7,
            head: HEAD,
            pages,
            fail: None,
            reads: Mutex::default(),
            gates: None,
        }
    }

    pub(super) fn reads(&self) -> Vec<String> {
        self.reads.lock().unwrap().clone()
    }

    fn answer(&self, request: &ApiRequest) -> Result<serde_json::Value, GitHubError> {
        let body = request.body.as_ref().ok_or(GitHubError::InvalidData)?;
        let query = body["query"].as_str().unwrap_or_default();
        let variables = &body["variables"];
        let after = variables["after"].as_str();
        let mut reads = self.reads.lock().unwrap();
        if query.contains("NativeAddressThreads(") {
            let (owner, name) = self.repository.split_once('/').unwrap();
            // Compared without printing the pull request's identity.
            assert!(
                (
                    variables["owner"].as_str(),
                    variables["repo"].as_str(),
                    variables["number"].as_u64()
                ) == (Some(owner), Some(name), Some(self.number)),
                "the read targets the clicked pull request"
            );
            let index = after.map_or(0, |cursor| cursor[1..].parse::<usize>().unwrap());
            reads.push(format!("threads page {index}"));
            if self.fail == Some(reads.len()) {
                return Err(GitHubError::Network);
            }
            let nodes: Vec<_> = self.pages[index]
                .iter()
                .map(|thread| {
                    serde_json::json!({"id": thread.id, "isResolved": thread.resolved,
                        "isOutdated": false, "path": thread.path, "line": 3})
                })
                .collect();
            let next = (index + 1 < self.pages.len()).then(|| format!("p{}", index + 1));
            return Ok(serde_json::json!({"data": {"repository": {"pullRequest": {
                "headRefOid": self.head,
                "reviewThreads": {"pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
                    "nodes": nodes}
            }}}}));
        }
        if query.contains("NativeAddressThreadComments(") {
            let id = variables["id"].as_str().unwrap_or_default();
            let first = variables["first"].as_u64().unwrap() as usize;
            let cursor = after.map_or(0, |cursor| cursor[1..].parse::<usize>().unwrap());
            let thread = self
                .pages
                .iter()
                .flatten()
                .find(|thread| thread.id == id)
                .ok_or(GitHubError::NotFound)?;
            if thread.max_page.is_some_and(|most| first > most) {
                reads.push(format!("comments of {id} too large at {first}"));
                return Err(GitHubError::TooLarge);
            }
            // The cursor counts comments, so a smaller page resumes in place.
            let size = first.min(thread.page).max(1);
            let page = cursor / size;
            reads.push(format!("comments of {id} page {page}"));
            if self.fail == Some(reads.len()) {
                return Err(GitHubError::Network);
            }
            let start = cursor;
            let end = (start + size).min(thread.bodies.len());
            let nodes: Vec<_> = thread.bodies[start..end]
                .iter()
                .enumerate()
                .map(|(index, body)| {
                    serde_json::json!({"author": {"login": "fixture-reviewer"}, "body": body,
                        "diffHunk": format!("@@ hunk of {} {} @@", thread.id, start + index)})
                })
                .collect();
            let next = (end < thread.bodies.len()).then(|| format!("c{end}"));
            return Ok(serde_json::json!({"data": {"node": {
                "id": thread.id,
                "isResolved": thread.resolved || thread.resolved_later,
                "pullRequest": {"number": self.number, "headRefOid": self.head,
                    "repository": {"nameWithOwner": self.repository}},
                "comments": {"pageInfo": {"hasNextPage": next.is_some(), "endCursor": next},
                    "nodes": nodes}
            }}}));
        }
        // Address Unresolved Comments makes no other read; a list reload
        // in a test is answered by showing rows directly.
        Err(GitHubError::Network)
    }
}

impl Transport for Review {
    fn request<'a>(
        &'a self,
        _: &'a AccountScope,
        request: ApiRequest,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<ApiResponse, GitHubError>> + Send + 'a>,
    > {
        let held = self.gates.as_ref().map(|gates| gates.hold());
        Box::pin(async move {
            if let Some(held) = held {
                let _ = held.await;
            }
            let body = self.answer(&request)?;
            Ok(ApiResponse {
                status: 200,
                headers: Default::default(),
                body,
            })
        })
    }
}
