use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{AccountScope, ApiRequest, ApiResponse, GitHubError, HttpTransport, Transport};

const MAX_CACHE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CACHE_ENTRIES: usize = 64;
const CACHE_LIFETIME: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    account: AccountScope,
    request: String,
}

struct Entry {
    inserted: Instant,
    bytes: usize,
    response: ApiResponse,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<CacheKey, Entry>,
    pending: HashMap<CacheKey, u64>,
    sequence: u64,
    seen_disk_epoch: u64,
}

impl Cache {
    fn begin(&mut self, key: CacheKey) -> u64 {
        self.sequence = self.sequence.wrapping_add(1);
        self.entries.remove(&key);
        self.pending.insert(key, self.sequence);
        // Dropped futures cannot leave an unbounded pending-key table.
        while self.pending.len() > MAX_CACHE_ENTRIES {
            let oldest = self
                .pending
                .iter()
                .min_by_key(|(_, sequence)| **sequence)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.pending.remove(&oldest);
            }
        }
        self.sequence
    }

    fn complete(&mut self, key: CacheKey, sequence: u64, response: Option<ApiResponse>) {
        if self.pending.get(&key) != Some(&sequence) {
            return;
        }
        self.pending.remove(&key);
        if let Some(response) = response {
            self.insert(key, response);
        }
    }

    fn insert(&mut self, key: CacheKey, response: ApiResponse) {
        let bytes = response.body.to_string().len();
        if bytes > MAX_CACHE_BYTES {
            return;
        }
        self.entries.insert(
            key,
            Entry {
                inserted: Instant::now(),
                bytes,
                response,
            },
        );
        while self.entries.len() > MAX_CACHE_ENTRIES
            || self
                .entries
                .values()
                .map(|entry| entry.bytes)
                .sum::<usize>()
                > MAX_CACHE_BYTES
        {
            let oldest = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.inserted)
                .map(|(key, _)| key.clone());
            if let Some(oldest) = oldest {
                self.entries.remove(&oldest);
            } else {
                break;
            }
        }
    }
}

/// All views can share this cache without sharing an account's identity.
#[derive(Clone)]
pub struct GitHubClients {
    transport: Arc<dyn Transport>,
    cache: Arc<Mutex<Cache>>,
    data_cache: Option<Arc<crate::data_cache::DataCache>>,
    revocation_generation: Arc<AtomicU64>,
    revoked_at: Arc<Mutex<HashMap<String, u64>>>,
}

impl Default for GitHubClients {
    fn default() -> Self {
        Self::with_transport(Arc::new(HttpTransport::default()))
    }
}

impl GitHubClients {
    pub fn with_transport(transport: Arc<dyn Transport>) -> Self {
        Self {
            transport,
            cache: Arc::new(Mutex::new(Cache::default())),
            data_cache: None,
            revocation_generation: Arc::new(AtomicU64::new(0)),
            revoked_at: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn has_data_cache(&self) -> bool {
        self.data_cache.is_some()
    }

    /// Monotonic counter incremented whenever any client observes credential or
    /// access revocation, even if the originating UI task is later cancelled.
    pub fn revocation_generation(&self) -> u64 {
        self.revocation_generation.load(Ordering::Acquire)
    }

    /// Whether `account` (or its shared `gh` login) has recorded a revocation
    /// strictly after `since_generation`.
    pub fn is_revoked_since(&self, account: &AccountScope, since_generation: u64) -> bool {
        let map = self.revoked_at.lock().unwrap_or_else(|p| p.into_inner());
        map.get(&account.key())
            .is_some_and(|&generation| generation > since_generation)
            || map
                .get(&format!(
                    "login:{}",
                    account.username().to_ascii_lowercase()
                ))
                .is_some_and(|&generation| generation > since_generation)
    }

    pub(crate) fn record_account_revocation(&self, account: &AccountScope, login_wide: bool) {
        let generation = self.revocation_generation.fetch_add(1, Ordering::AcqRel) + 1;
        let mut map = self.revoked_at.lock().unwrap_or_else(|p| p.into_inner());
        map.insert(account.key(), generation);
        if login_wide {
            map.insert(
                format!("login:{}", account.username().to_ascii_lowercase()),
                generation,
            );
        }
    }

    /// Attach the process-wide disk data cache so write invalidations clear
    /// persisted read models for the written account as well.
    pub fn with_data_cache(mut self, data_cache: Arc<crate::data_cache::DataCache>) -> Self {
        let disk_epoch = data_cache.disk_epoch();
        self.cache
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .seen_disk_epoch = disk_epoch;
        self.data_cache = Some(data_cache);
        self
    }

    pub fn for_account(&self, account: AccountScope) -> GitHubClient {
        GitHubClient {
            account,
            shared: self.clone(),
        }
    }

    pub fn clear(&self) {
        let disk_epoch = self.data_cache.as_ref().map(|dc| dc.disk_epoch());
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.entries.clear();
        cache.pending.clear();
        if let Some(epoch) = disk_epoch {
            cache.seen_disk_epoch = epoch;
        }
    }

    fn sync_cross_process_epoch(&self) -> u64 {
        let Some(data_cache) = &self.data_cache else {
            return 0;
        };
        let disk_epoch = data_cache.disk_epoch();
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if disk_epoch != cache.seen_disk_epoch {
            cache.entries.clear();
            cache.pending.clear();
            cache.seen_disk_epoch = disk_epoch;
        }
        disk_epoch
    }

    /// Acknowledge a local disk-epoch increment only when `after` is at most
    /// one step ahead of `before` (our own write/remove). If another process
    /// also advanced the epoch in the meantime, purge the 60s HTTP cache too.
    fn acknowledge_local_disk_epoch(&self, before: u64, after: u64) {
        let mut cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        if after > before.saturating_add(1) || (after != before && cache.seen_disk_epoch != before)
        {
            cache.entries.clear();
            cache.pending.clear();
        }
        cache.seen_disk_epoch = after;
    }

    /// Every cached and in-flight request, as `cached account path` and
    /// `pending account path`, sorted.
    #[cfg(test)]
    pub(crate) fn cache_contents(&self) -> Vec<String> {
        let cache = self.cache.lock().unwrap_or_else(|p| p.into_inner());
        let name = |kind: &str, key: &CacheKey| {
            format!(
                "{kind} {}/{} {}",
                key.account.username(),
                key.account.organization(),
                key.request
            )
        };
        let mut contents: Vec<String> = cache
            .entries
            .keys()
            .map(|key| name("cached", key))
            .chain(cache.pending.keys().map(|key| name("pending", key)))
            .collect();
        contents.sort();
        contents
    }
}

#[derive(Clone)]
pub struct GitHubClient {
    pub account: AccountScope,
    shared: GitHubClients,
}

pub struct Loaded<T> {
    pub value: T,
    /// A cached snapshot cannot acknowledge a possibly committed write.
    pub from_cache: bool,
    /// How long ago GitHub returned this response; zero when just read.
    pub age: Duration,
}

impl GitHubClient {
    /// Clear only the in-memory 60-second response cache and pending entries
    /// for this account without performing synchronous disk I/O.
    pub fn invalidate_memory(&self) {
        let mut cache = self.shared.cache.lock().unwrap_or_else(|p| p.into_inner());
        cache.entries.retain(|key, _| key.account != self.account);
        cache.pending.retain(|key, _| key.account != self.account);
    }

    pub fn invalidate(&self) {
        self.invalidate_memory();
        if let Some(data_cache) = &self.shared.data_cache {
            let before = self.shared.sync_cross_process_epoch();
            data_cache.invalidate_account_sync(&self.account.key());
            self.shared
                .acknowledge_local_disk_epoch(before, data_cache.disk_epoch());
        }
    }

    /// Evict in-memory and cached GitHub data entries for an ordinary write
    /// while preserving persisted `seen-prs:` unread tracking across restarts.
    fn invalidate_for_write(&self) {
        self.invalidate_memory();
        if let Some(data_cache) = &self.shared.data_cache {
            let before = self.shared.sync_cross_process_epoch();
            data_cache.invalidate_account_data_sync(&self.account.key());
            self.shared
                .acknowledge_local_disk_epoch(before, data_cache.disk_epoch());
        }
    }

    /// Evict in-memory and disk cache entries for every organization sharing
    /// this client's GitHub username (including disk-only sibling organizations
    /// never loaded in memory during this process).
    pub(crate) fn invalidate_login(&self) {
        {
            let mut cache = self.shared.cache.lock().unwrap_or_else(|p| p.into_inner());
            cache.entries.retain(|key, _| {
                !key.account
                    .username()
                    .eq_ignore_ascii_case(self.account.username())
            });
            cache.pending.retain(|key, _| {
                !key.account
                    .username()
                    .eq_ignore_ascii_case(self.account.username())
            });
        }
        if let Some(data_cache) = &self.shared.data_cache {
            let before = self.shared.sync_cross_process_epoch();
            data_cache.invalidate_login_sync(self.account.username());
            self.shared
                .acknowledge_local_disk_epoch(before, data_cache.disk_epoch());
        }
    }

    pub async fn request(
        &self,
        request: ApiRequest,
        force: bool,
    ) -> Result<Loaded<ApiResponse>, GitHubError> {
        self.request_inner(request, force, true).await
    }

    /// Sends an optional/best-effort read (such as org Copilot seat or enterprise
    /// billing endpoints) where a `403` indicates missing optional scope rather
    /// than account-wide credential revocation.
    pub(super) async fn request_optional(
        &self,
        request: ApiRequest,
        force: bool,
    ) -> Result<Loaded<ApiResponse>, GitHubError> {
        self.request_inner(request, force, false).await
    }

    async fn request_inner(
        &self,
        request: ApiRequest,
        force: bool,
        revoke_on_denied: bool,
    ) -> Result<Loaded<ApiResponse>, GitHubError> {
        let key = CacheKey {
            account: self.account.clone(),
            request: request.cache_key(),
        };
        if request.is_write {
            // Also invalidate on uncertain/failed writes. A prior cached GET
            // must not be mistaken for post-write verification, while seen-PR
            // unread indicators remain intact across ordinary writes.
            self.invalidate_for_write();
        } else if !force {
            self.shared.sync_cross_process_epoch();
            let cached = self
                .shared
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .entries
                .get(&key)
                .filter(|entry| entry.inserted.elapsed() < CACHE_LIFETIME)
                .map(|entry| (entry.response.clone(), entry.inserted.elapsed()));
            if let Some((response, age)) = cached {
                return Ok(Loaded {
                    value: response,
                    from_cache: true,
                    age,
                });
            }
        }
        let is_write = request.is_write;
        let sequence = if !is_write {
            Some(
                self.shared
                    .cache
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .begin(key.clone()),
            )
        } else {
            None
        };
        let result = self.send(request).await;
        let login_revoked = matches!(
            result,
            Err(GitHubError::Authentication | GitHubError::CliUnavailable)
        );
        let access_revoked =
            login_revoked || (revoke_on_denied && matches!(result, Err(GitHubError::Denied)));
        if access_revoked {
            self.shared
                .record_account_revocation(&self.account, login_revoked);
        }
        if login_revoked {
            self.invalidate_login();
        } else if access_revoked {
            // Reads begun before credentials were revoked must not stay cached
            // in memory or on disk, and seen-PR snapshots are evicted too.
            self.invalidate();
        } else if is_write {
            // Reads begun during an ordinary write must not stay cached in
            // memory or on disk, while preserving persisted seen-PR tracking.
            self.invalidate_for_write();
        } else if let Some(sequence) = sequence {
            self.shared
                .cache
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .complete(key, sequence, result.as_ref().ok().cloned());
        }
        Ok(Loaded {
            value: result?,
            from_cache: false,
            age: Duration::ZERO,
        })
    }

    /// A read that never touches the shared response cache: nothing is
    /// looked up, stored, invalidated or displaced. For responses another
    /// store owns, such as the per-login quota.
    pub(crate) async fn request_uncached(
        &self,
        request: ApiRequest,
    ) -> Result<ApiResponse, GitHubError> {
        debug_assert!(!request.is_write, "writes always invalidate the cache");
        self.send(request).await
    }

    async fn send(&self, request: ApiRequest) -> Result<ApiResponse, GitHubError> {
        let is_write = request.is_write;
        self.shared
            .transport
            .request(&self.account, request)
            .await
            .and_then(|mut response| {
                response.body = response.clone().checked(is_write)?;
                Ok(response)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[derive(Default)]
    struct DeferredTransport {
        calls: std::sync::atomic::AtomicUsize,
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl Transport for DeferredTransport {
        fn request<'a>(
            &'a self,
            _: &'a AccountScope,
            _: ApiRequest,
        ) -> super::super::transport::ApiFuture<'a> {
            Box::pin(async move {
                let sequence = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                if sequence == 0 {
                    self.started.notify_one();
                    self.release.notified().await;
                }
                Ok(ApiResponse {
                    status: 200,
                    headers: Default::default(),
                    body: json!({"sequence":sequence}),
                })
            })
        }
    }

    #[tokio::test]
    async fn a_late_older_read_cannot_replace_a_forced_refresh_in_the_cache() {
        let transport = Arc::new(DeferredTransport::default());
        let clients = GitHubClients::with_transport(transport.clone());
        let client = clients.for_account(AccountScope::new("first", "team").unwrap());
        let old_client = client.clone();
        let old = tokio::spawn(async move {
            old_client
                .request(ApiRequest::get("/repos/team/repo"), false)
                .await
        });
        transport.started.notified().await;
        assert_eq!(
            client
                .request(ApiRequest::get("/repos/team/repo"), true)
                .await
                .unwrap()
                .value
                .body["sequence"],
            1
        );
        transport.release.notify_one();
        assert_eq!(old.await.unwrap().unwrap().value.body["sequence"], 0);
        let cached = client
            .request(ApiRequest::get("/repos/team/repo"), false)
            .await
            .unwrap();
        assert!(cached.from_cache);
        assert_eq!(
            cached.value.body["sequence"], 1,
            "late old reads must not replace the acknowledged refresh"
        );
    }

    #[tokio::test]
    async fn clearing_cache_during_a_read_prevents_late_repopulation() {
        let transport = Arc::new(DeferredTransport::default());
        let clients = GitHubClients::with_transport(transport.clone());
        let client = clients.for_account(AccountScope::new("first", "team").unwrap());
        let old_client = client.clone();
        let old = tokio::spawn(async move {
            old_client
                .request(ApiRequest::get("/repos/team/repo"), false)
                .await
        });
        transport.started.notified().await;
        clients.clear();
        transport.release.notify_one();
        old.await.unwrap().unwrap();
        let current = client
            .request(ApiRequest::get("/repos/team/repo"), false)
            .await
            .unwrap();
        assert!(!current.from_cache);
        assert_eq!(current.value.body["sequence"], 1);
    }

    #[derive(Default)]
    struct RecordingTransport {
        calls: Mutex<Vec<(String, ApiRequest)>>,
    }

    impl Transport for RecordingTransport {
        fn request<'a>(
            &'a self,
            account: &'a AccountScope,
            request: ApiRequest,
        ) -> super::super::transport::ApiFuture<'a> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push((account.key(), request.clone()));
                if request.is_write {
                    return Err(GitHubError::UnknownWriteResult);
                }
                Ok(ApiResponse {
                    status: 200,
                    headers: Default::default(),
                    body: json!({"account":account.key(),"request":request.path}),
                })
            })
        }
    }

    #[tokio::test]
    async fn shared_cache_separates_accounts_queries_and_pages_and_force_really_fetches() {
        let transport = Arc::new(RecordingTransport::default());
        let clients = GitHubClients::with_transport(transport.clone());
        let first = clients.for_account(AccountScope::new("first", "team").unwrap());
        let second = clients.for_account(AccountScope::new("second", "team").unwrap());
        let request = ApiRequest::get("/repos/team/private/issues?page=1");
        assert_eq!(
            first
                .request(request.clone(), false)
                .await
                .unwrap()
                .value
                .body["account"],
            "team/first"
        );
        let loaded = second.request(request.clone(), false).await.unwrap();
        assert!(!loaded.from_cache);
        assert_eq!(loaded.value.body["account"], "team/second");
        assert!(
            first
                .request(request.clone(), false)
                .await
                .unwrap()
                .from_cache
        );
        assert_eq!(transport.calls.lock().unwrap().len(), 2);
        assert!(
            !first
                .request(request.clone(), true)
                .await
                .unwrap()
                .from_cache
        );
        first
            .request(ApiRequest::get("/repos/team/private/issues?page=2"), false)
            .await
            .unwrap();
        for cursor in ["first-page", "next-page"] {
            first
                .request(
                    ApiRequest::graphql("query { fixture }", json!({"cursor":cursor}), false),
                    false,
                )
                .await
                .unwrap();
        }
        assert_eq!(transport.calls.lock().unwrap().len(), 6);
        let calls = transport.calls.lock().unwrap();
        assert_eq!(calls[0].0, "team/first");
        assert_eq!(calls[1].0, "team/second");
        assert!(calls[3].1.path.ends_with("page=2"));
    }

    #[tokio::test]
    async fn unknown_writes_are_not_replayed_and_invalidate_only_their_accounts_snapshots() {
        let transport = Arc::new(RecordingTransport::default());
        let clients = GitHubClients::with_transport(transport.clone());
        let first = clients.for_account(AccountScope::new("first", "team").unwrap());
        let second = clients.for_account(AccountScope::new("second", "team").unwrap());
        let read = ApiRequest::get("/repos/team/private/pulls/7");
        first.request(read.clone(), false).await.unwrap();
        second.request(read.clone(), false).await.unwrap();
        let write = ApiRequest::post(
            "/repos/team/private/issues/7/comments",
            json!({"body":"one confirmed write"}),
        );
        assert!(matches!(
            first.request(write, false).await,
            Err(GitHubError::UnknownWriteResult)
        ));
        assert!(!first.request(read.clone(), false).await.unwrap().from_cache);
        assert!(second.request(read, false).await.unwrap().from_cache);
        assert_eq!(
            transport
                .calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, r)| r.is_write)
                .count(),
            1
        );
        clients.clear();
        assert!(
            !second
                .request(ApiRequest::get("/repos/team/private/pulls/7"), false)
                .await
                .unwrap()
                .from_cache
        );
    }

    #[tokio::test]
    async fn authentication_failure_invalidates_memory_and_disk_caches_for_that_account() {
        struct AuthRevokingTransport {
            fail_teams: std::sync::atomic::AtomicBool,
        }
        impl Transport for AuthRevokingTransport {
            fn request<'a>(
                &'a self,
                account: &'a AccountScope,
                request: ApiRequest,
            ) -> super::super::transport::ApiFuture<'a> {
                Box::pin(async move {
                    if request.path.ends_with("/teams")
                        && self.fail_teams.load(std::sync::atomic::Ordering::SeqCst)
                    {
                        return Err(GitHubError::Authentication);
                    }
                    Ok(ApiResponse {
                        status: 200,
                        headers: Default::default(),
                        body: json!({"account": account.key(), "path": request.path}),
                    })
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let disk_path = dir.path().join(crate::data_cache::FILE_NAME);
        let now_ms = 1_760_000_000_000;
        let disk = Arc::new(crate::data_cache::DataCache::open(
            Some(disk_path.clone()),
            now_ms,
        ));
        let generation = disk.clear_generation();
        disk.put(
            generation,
            "org-repos:team/first",
            &json!(["secret"]),
            now_ms,
        )
        .unwrap()
        .commit()
        .unwrap();
        disk.put(
            generation,
            "org-repos:team/second",
            &json!(["other"]),
            now_ms,
        )
        .unwrap()
        .commit()
        .unwrap();

        let transport = Arc::new(AuthRevokingTransport {
            fail_teams: std::sync::atomic::AtomicBool::new(true),
        });
        let clients = GitHubClients::with_transport(transport).with_data_cache(disk);
        let first = clients.for_account(AccountScope::new("first", "team").unwrap());
        let second = clients.for_account(AccountScope::new("second", "team").unwrap());
        let repos_req = ApiRequest::get("/orgs/team/repos");

        // Warm 60-second in-memory cache for both accounts.
        assert!(
            !first
                .request(repos_req.clone(), false)
                .await
                .unwrap()
                .from_cache
        );
        assert!(
            first
                .request(repos_req.clone(), false)
                .await
                .unwrap()
                .from_cache
        );
        assert!(
            !second
                .request(repos_req.clone(), false)
                .await
                .unwrap()
                .from_cache
        );
        assert!(
            second
                .request(repos_req.clone(), false)
                .await
                .unwrap()
                .from_cache
        );

        // Authentication failure on Teams must purge first's in-memory and disk caches,
        // without touching second's caches.
        assert!(matches!(
            first
                .request(ApiRequest::get("/orgs/team/teams"), false)
                .await,
            Err(GitHubError::Authentication)
        ));
        assert!(
            !first
                .request(repos_req.clone(), false)
                .await
                .unwrap()
                .from_cache,
            "returning to Repositories must not reuse pre-revocation 60s cached responses"
        );
        assert!(
            second.request(repos_req, false).await.unwrap().from_cache,
            "another account's 60s cache must remain intact"
        );
        let reopened = crate::data_cache::DataCache::open(Some(disk_path), now_ms + 10);
        assert!(
            reopened
                .get::<serde_json::Value>("org-repos:team/first", now_ms + 10)
                .is_none()
        );
        assert!(
            reopened
                .get::<serde_json::Value>("org-repos:team/second", now_ms + 10)
                .is_some()
        );
    }

    #[tokio::test]
    async fn cross_process_disk_eviction_clears_other_process_http_cache() {
        use std::sync::atomic::AtomicUsize;

        struct CountingTransport {
            calls: AtomicUsize,
        }
        impl Transport for CountingTransport {
            fn request<'a>(
                &'a self,
                account: &'a AccountScope,
                request: ApiRequest,
            ) -> super::super::transport::ApiFuture<'a> {
                Box::pin(async move {
                    self.calls.fetch_add(1, Ordering::SeqCst);
                    Ok(ApiResponse {
                        status: 200,
                        headers: Default::default(),
                        body: json!({"account": account.key(), "path": request.path}),
                    })
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let disk_path = dir.path().join(crate::data_cache::FILE_NAME);
        let now_ms = 1_760_000_000_000i64;
        let cache_b = Arc::new(crate::data_cache::DataCache::open(
            Some(disk_path.clone()),
            now_ms,
        ));
        let transport = Arc::new(CountingTransport {
            calls: AtomicUsize::new(0),
        });
        let clients_b = GitHubClients::with_transport(transport.clone()).with_data_cache(cache_b);
        let client_b = clients_b.for_account(AccountScope::new("first", "team").unwrap());
        let req = ApiRequest::get("/orgs/team/repos");

        assert!(
            !client_b
                .request(req.clone(), false)
                .await
                .unwrap()
                .from_cache
        );
        assert!(
            client_b
                .request(req.clone(), false)
                .await
                .unwrap()
                .from_cache
        );

        // Process A revokes first on the shared disk cache.
        let cache_a = crate::data_cache::DataCache::open(Some(disk_path), now_ms + 5);
        cache_a.invalidate_account_sync("team/first");

        // Process B's next non-forced request must bypass the pre-revocation 60s HTTP cache.
        assert!(
            !client_b.request(req, false).await.unwrap().from_cache,
            "cross-process revocation must invalidate another process's 60s HTTP cache"
        );
        assert_eq!(transport.calls.load(Ordering::SeqCst), 2);
    }
}
