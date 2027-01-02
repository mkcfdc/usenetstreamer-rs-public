//! Redis + RedisJSON cache layer with L1 in-memory TTL cache and graceful fallback.

use moka::future::Cache as MokaCache;
use moka::Expiry;
use redis::aio::ConnectionManager;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

struct RedisHolder {
    url: String,
    conn: Option<ConnectionManager>,
    last_fail: Option<Instant>,
}

#[derive(Clone)]
struct TtlEntry {
    value: Arc<str>,
    ttl: Duration,
}

/// How long a missing key is remembered locally. Writes through this process
/// clear the entry immediately; writes from another process become visible
/// after at most this long.
const ABSENT_TTL: Duration = Duration::from_secs(5);

impl Cache {
    async fn known_absent(&self, key: &str) -> bool {
        self.l1_absent.get(key).await.is_some()
    }

    async fn remember_absent(&self, key: &str) {
        self.l1_absent.insert(key.to_string(), ()).await;
    }

    async fn forget_absent(&self, key: &str) {
        self.l1_absent.invalidate(key).await;
    }
}

struct PerEntryTtl;

impl Expiry<String, TtlEntry> for PerEntryTtl {
    fn expire_after_create(
        &self,
        _key: &String,
        value: &TtlEntry,
        _created_at: Instant,
    ) -> Option<Duration> {
        Some(value.ttl)
    }
}

pub struct Cache {
    redis: Mutex<RedisHolder>,
    /// In-process cache with per-entry TTLs (search 24 h, metadata 7 d).
    /// Also the fallback when Redis is unreachable.
    l1_json: MokaCache<String, TtlEntry>,
    /// In-process cache for opaque tokens and resolved URLs.
    l1_str: MokaCache<String, TtlEntry>,
    /// Keys that Redis recently reported as missing, remembered briefly so warm
    /// searches do not re-query the same absent status keys on every request.
    l1_absent: MokaCache<String, ()>,
    inflight: Mutex<std::collections::HashMap<String, Arc<Mutex<()>>>>,
}

impl Cache {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            redis: Mutex::new(RedisHolder {
                url: String::new(),
                conn: None,
                last_fail: None,
            }),
            l1_json: MokaCache::builder()
                .max_capacity(4000)
                .expire_after(PerEntryTtl)
                .build(),
            l1_str: MokaCache::builder()
                .max_capacity(8000)
                .expire_after(PerEntryTtl)
                .build(),
            l1_absent: MokaCache::builder()
                .max_capacity(20_000)
                .time_to_live(ABSENT_TTL)
                .build(),
            inflight: Mutex::new(std::collections::HashMap::new()),
        })
    }

    async fn get_conn(&self, url: &str) -> Option<ConnectionManager> {
        if url.trim().is_empty() {
            return None;
        }
        let mut h = self.redis.lock().await;
        if h.url == url {
            if let Some(ref c) = h.conn {
                return Some(c.clone());
            }
            if let Some(lf) = h.last_fail {
                if lf.elapsed() < Duration::from_secs(15) {
                    return None;
                }
            }
        }
        h.url = url.to_string();
        h.conn = None;
        let Ok(client) = redis::Client::open(url) else {
            h.last_fail = Some(Instant::now());
            return None;
        };
        // Record failure up front so a cancelled attempt also prevents immediate retries.
        h.last_fail = Some(Instant::now());
        let config = redis::aio::ConnectionManagerConfig::new()
            .set_number_of_retries(0)
            .set_connection_timeout(Duration::from_millis(500))
            .set_response_timeout(Duration::from_millis(500));
        let res = tokio::time::timeout(
            Duration::from_secs(1),
            ConnectionManager::new_with_config(client, config),
        )
        .await;
        match res {
            Ok(Ok(mgr)) => {
                h.last_fail = None;
                h.conn = Some(mgr.clone());
                Some(mgr)
            }
            _ => {
                h.last_fail = Some(Instant::now());
                None
            }
        }
    }

    pub async fn ping(&self, url: &str) -> bool {
        let Some(mut conn) = self.get_conn(url).await else {
            return false;
        };
        let res: Result<String, _> = redis::cmd("PING").query_async(&mut conn).await;
        matches!(res, Ok(ref s) if s == "PONG")
    }

    /// Run compute once for concurrent callers of the same key.
    pub async fn single_flight<T, F, Fut>(&self, key: &str, compute: F) -> T
    where
        F: FnOnce() -> Fut,
        Fut: std::future::Future<Output = T>,
    {
        let lock = {
            let mut map = self.inflight.lock().await;
            map.entry(key.to_string())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = lock.lock().await;
        let out = compute().await;
        let mut map = self.inflight.lock().await;
        if Arc::strong_count(&lock) <= 2 {
            map.remove(key);
        }
        out
    }
}

mod batch;
mod json;
mod keyspace;
mod strings;

use json::unwrap_redis_json_array;
use json::write_json;
pub use keyspace::{
    generate_opaque_token, keys, md5_hex, AVAIL_MISSING_TTL_SEC, AVAIL_OK_TTL_SEC,
    CINEMETA_TTL_SEC, NZBCHECK_TTL_SEC, NZB_BODY_TTL_SEC, NZB_TOKEN_TTL_SEC,
    PARTIAL_SEARCH_TTL_SEC, RESOLVED_NZB_TTL_SEC, SEARCH_TTL_SEC, STREAM_TTL_SEC,
};
