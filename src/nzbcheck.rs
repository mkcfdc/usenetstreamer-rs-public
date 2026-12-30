//! Optional NZBCheck release health service client (fail-open, cached in Redis).
//!
//! Every checked release is cached, including releases NZBCheck has no record of
//! ("unknown", stored as `{"is_complete":null}`, which callers treat exactly like a
//! missing entry). Without that, releases unknown to NZBCheck were re-queried on
//! every search. Fully cached checks are answered from Redis; entries close to
//! expiry are refreshed in the background (stale-while-revalidate).

use crate::cache::{keys, Cache, NZBCHECK_TTL_SEC};
use crate::config::Config;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

/// Positive ("complete") results change rarely.
pub const NZBCHECK_COMPLETE_TTL_SEC: u64 = 6 * 3600;
/// Negative ("incomplete") results are kept for the original 30 minutes.
pub const NZBCHECK_INCOMPLETE_TTL_SEC: u64 = NZBCHECK_TTL_SEC;
/// Releases NZBCheck does not know about.
pub const NZBCHECK_UNKNOWN_TTL_SEC: u64 = 2 * 3600;
/// Refresh a cached entry in the background once less than this remains.
const REFRESH_BEFORE_SEC: i64 = 600;

#[derive(Clone, Debug, Serialize)]
pub struct NzbCheckItem {
    pub source_indexer: String,
    pub file_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NzbCheckStatus {
    pub is_complete: Option<bool>,
    #[serde(default)]
    pub status_message: Option<String>,
}

#[derive(Deserialize)]
struct NzbCheckApiResp {
    #[serde(default)]
    data: HashMap<String, NzbCheckStatus>,
}

fn item_id(item: &NzbCheckItem) -> String {
    format!(
        "{}:{}",
        item.source_indexer.to_ascii_lowercase(),
        item.file_id
    )
}

fn ttl_for(status: &NzbCheckStatus) -> u64 {
    match status.is_complete {
        Some(true) => NZBCHECK_COMPLETE_TTL_SEC,
        Some(false) => NZBCHECK_INCOMPLETE_TTL_SEC,
        None => NZBCHECK_UNKNOWN_TTL_SEC,
    }
}

fn unknown() -> NzbCheckStatus {
    NzbCheckStatus {
        is_complete: None,
        status_message: None,
    }
}

/// Query NZBCheck for `items` and cache every outcome. Returns statuses by
/// `indexer:file_id`; unknown releases are returned as `is_complete: null`.
/// `None` means the service could not be queried.
async fn fetch_and_store(
    http: &reqwest::Client,
    cfg: &Config,
    cache: &Cache,
    items: &[NzbCheckItem],
) -> Option<HashMap<String, NzbCheckStatus>> {
    let url = format!("{}/status/search", cfg.nzb_check_url());
    let mut req = http
        .post(&url)
        .json(&serde_json::json!({ "items": items }))
        .timeout(Duration::from_secs(10));
    let key = cfg.nzb_check_api_key();
    if !key.is_empty() {
        req = req.header("X-API-KEY", key);
    }
    let parsed = match req.send().await {
        Ok(resp) if resp.status().is_success() => match resp.json::<NzbCheckApiResp>().await {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!("[NzbCheck] invalid response: {}", e.without_url());
                return None;
            }
        },
        Ok(resp) => {
            tracing::warn!("[NzbCheck] HTTP {}", resp.status().as_u16());
            return None;
        }
        Err(e) => {
            tracing::warn!("[NzbCheck] batch check failed: {}", e.without_url());
            return None;
        }
    };
    let redis_url = cfg.redis_url();
    let mut out = HashMap::with_capacity(items.len());
    let mut groups: HashMap<u64, Vec<(String, NzbCheckStatus)>> = HashMap::new();
    for item in items {
        let id = item_id(item);
        let st = parsed.data.get(&id).cloned().unwrap_or_else(unknown);
        let ck = keys::nzbcheck(&item.source_indexer, &item.file_id);
        groups
            .entry(ttl_for(&st))
            .or_default()
            .push((ck, st.clone()));
        out.insert(id, st);
    }
    for (ttl, writes) in &groups {
        cache.set_json_batch(&redis_url, writes, *ttl).await;
    }
    Some(out)
}

static REFRESHING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

/// Refresh cached entries in the background, skipping items already being refreshed.
fn spawn_refresh(
    http: &reqwest::Client,
    cfg: &Config,
    cache: &Arc<Cache>,
    items: Vec<NzbCheckItem>,
) {
    let mut batch = Vec::new();
    {
        let mut set = REFRESHING.lock().unwrap_or_else(|e| e.into_inner());
        for item in items {
            if set.insert(item_id(&item)) {
                batch.push(item);
            }
        }
    }
    if batch.is_empty() {
        return;
    }
    let (http, cfg, cache) = (http.clone(), cfg.clone(), cache.clone());
    tokio::spawn(async move {
        let _ = fetch_and_store(&http, &cfg, &cache, &batch).await;
        let mut set = REFRESHING.lock().unwrap_or_else(|e| e.into_inner());
        for item in &batch {
            set.remove(&item_id(item));
        }
    });
}

pub async fn check_nzb_batch(
    http: &reqwest::Client,
    cfg: &Config,
    cache: &Arc<Cache>,
    items: &[NzbCheckItem],
) -> HashMap<String, NzbCheckStatus> {
    let mut out = HashMap::new();
    if !cfg.nzb_check_enabled() || items.is_empty() {
        return out;
    }
    let mut missing = Vec::new();
    let redis_url = cfg.redis_url();
    let cache_keys: Vec<String> = items
        .iter()
        .map(|item| keys::nzbcheck(&item.source_indexer, &item.file_id))
        .collect();
    let cached = cache
        .get_json_batch::<NzbCheckStatus>(&redis_url, &cache_keys)
        .await;
    let mut refresh = Vec::new();
    let mut hit_keys = Vec::new();
    let mut hit_items = Vec::new();
    for ((item, key), hit) in items.iter().zip(&cache_keys).zip(cached) {
        if let Some(hit) = hit {
            out.insert(item_id(item), hit);
            hit_keys.push(key.clone());
            hit_items.push(item.clone());
        } else {
            missing.push(item.clone());
        }
    }
    if !hit_keys.is_empty() {
        let ttls = cache.ttl_batch(&redis_url, &hit_keys).await;
        for (item, ttl) in hit_items.into_iter().zip(ttls) {
            // -2: Redis entry expired while the in-process copy is still present.
            if ttl.is_some_and(|t| t == -2 || (0..REFRESH_BEFORE_SEC).contains(&t)) {
                refresh.push(item);
            }
        }
    }
    if missing.is_empty() {
        spawn_refresh(http, cfg, cache, refresh);
        return out;
    }
    if let Some(fetched) = fetch_and_store(http, cfg, cache, &missing).await {
        out.extend(fetched);
    }
    spawn_refresh(http, cfg, cache, refresh);
    out
}

/// Report a failed release to NZBCheck when the feature is enabled. Fail-open.
pub async fn report_nzb_failure(
    http: &reqwest::Client,
    cfg: &Config,
    indexer: &str,
    file_id: &str,
    message: &str,
) {
    if !cfg.nzb_check_enabled() || indexer.is_empty() || file_id.is_empty() {
        return;
    }
    let url = format!("{}/status", cfg.nzb_check_url());
    let mut req = http
        .post(&url)
        .json(&serde_json::json!({
            "file_id": file_id,
            "indexer": indexer,
            "is_complete": false,
            "status_message": message,
        }))
        .timeout(Duration::from_secs(5));
    let key = cfg.nzb_check_api_key();
    if !key.is_empty() {
        req = req.header("X-API-KEY", key);
    }
    if let Err(e) = req.send().await {
        tracing::warn!("[NzbCheck] failure report failed: {}", e.without_url());
    }
}
