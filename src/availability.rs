//! Background Usenet article availability checks via `stremio-server-rs` `POST /nzb/check`.
//! Keeps NNTP credentials on the streaming server, reuses cached NZBs, respects indexer
//! rate-limit backoffs, and caches outcomes in Redis so search latency stays low.

use crate::cache::{keys, AVAIL_MISSING_TTL_SEC, AVAIL_OK_TTL_SEC};
use crate::http::nzb_proxy::fetch_nzb_bytes;
use crate::http::play::DEFAULT_SERVER_URL;
use crate::AppState;
use serde::Deserialize;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::Semaphore;

pub const AVAIL_OK: &str = "ok";
pub const AVAIL_MISSING: &str = "missing";

#[derive(Clone, Debug)]
pub struct CheckTarget {
    pub hash: String,
    pub download_url: String,
    pub indexer: Option<String>,
}

#[derive(Deserialize)]
struct ServerCheckResponse {
    available: bool,
    reason: Option<String>,
    #[serde(default)]
    checked: usize,
    #[serde(default)]
    errors: usize,
}

fn check_enabled() -> bool {
    !matches!(
        std::env::var("AVAIL_CHECK_ENABLED")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase()
            .as_str(),
        "0" | "false" | "no" | "off"
    )
}

pub fn max_checks_per_resolution() -> usize {
    std::env::var("AVAIL_CHECK_MAX_PER_RES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.min(5))
        .unwrap_or(2)
}

fn check_timeout_ms() -> u64 {
    std::env::var("AVAIL_CHECK_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(|ms| ms.clamp(500, 15_000))
        .unwrap_or(4000)
}

fn server_url(state: &AppState) -> String {
    let raw = state.db.get_or_set_setting(
        "STREMIO_SERVER_URL",
        DEFAULT_SERVER_URL,
        "Streaming server URL",
    );
    raw.trim().trim_end_matches('/').to_string()
}

fn limiter() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| Arc::new(Semaphore::new(3)))
}

/// Probe one release via `POST {server}/nzb/check` and cache the outcome.
pub async fn check_one(
    state: &AppState,
    redis_url: &str,
    target: &CheckTarget,
) -> Option<&'static str> {
    check(state, redis_url, target, false).await
}

async fn check(
    state: &AppState,
    redis_url: &str,
    target: &CheckTarget,
    force: bool,
) -> Option<&'static str> {
    if !check_enabled() {
        return None;
    }
    let avail_key = keys::availability(&target.hash);
    let cached = if force {
        None
    } else {
        state.cache.get_string(redis_url, &avail_key).await
    };
    if let Some(existing) = cached {
        return match existing.as_str() {
            AVAIL_OK => Some(AVAIL_OK),
            AVAIL_MISSING => Some(AVAIL_MISSING),
            _ => None,
        };
    }

    let server = server_url(state);
    if !(server.starts_with("http://") || server.starts_with("https://")) {
        return None;
    }

    let (nzb_bytes, _) = match fetch_nzb_bytes(
        state,
        redis_url,
        &target.hash,
        &target.download_url,
        target.indexer.as_deref(),
    )
    .await
    {
        Ok(v) => v,
        Err(_) => return None,
    };

    let nzb_text = String::from_utf8_lossy(&nzb_bytes);
    let timeout_ms = check_timeout_ms();
    let url = format!("{}/nzb/check", server);
    let resp = match state
        .http
        .post(&url)
        .json(&serde_json::json!({
            "nzb": nzb_text,
            "sample": 3,
            "timeoutMs": timeout_ms,
        }))
        .timeout(Duration::from_millis(timeout_ms + 1500))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        _ => return None,
    };

    let parsed: ServerCheckResponse = resp.json().await.ok()?;
    let verdict = if parsed.available && parsed.checked > 0 && (!force || parsed.errors == 0) {
        state
            .cache
            .set_string(redis_url, &avail_key, AVAIL_OK, AVAIL_OK_TTL_SEC)
            .await;
        Some(AVAIL_OK)
    } else if !parsed.available
        && matches!(
            parsed.reason.as_deref(),
            Some("missing-article" | "sample-only" | "no-video")
        )
    {
        state
            .cache
            .set_string(redis_url, &avail_key, AVAIL_MISSING, AVAIL_MISSING_TTL_SEC)
            .await;
        tracing::info!(
            hash = %target.hash,
            reason = ?parsed.reason,
            "[Availability] release marked unavailable"
        );
        Some(AVAIL_MISSING)
    } else {
        None
    };
    verdict
}

/// Spawn background availability checks for uncached candidates without blocking the response.
pub fn schedule_background_checks(
    state: Arc<AppState>,
    redis_url: String,
    targets: Vec<CheckTarget>,
) {
    if !check_enabled() || targets.is_empty() {
        return;
    }
    let sem = limiter().clone();
    for target in targets {
        let state = state.clone();
        let redis_url = redis_url.clone();
        let sem = sem.clone();
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            let lock_key = format!("avail:{}", target.hash);
            let state_ref = state.clone();
            let _ = state
                .cache
                .single_flight(&lock_key, || async move {
                    check_one(&state_ref, &redis_url, &target).await
                })
                .await;
        });
    }
}

/// Recheck a release whose failure mark is transient or of unknown cause.
/// Always performs a fresh check, since an earlier `ok` may predate the failure.
pub async fn recheck_failure(
    state: &AppState,
    redis_url: &str,
    target: &CheckTarget,
) -> Option<&'static str> {
    let lock_key = format!("avail:{}", target.hash);
    state
        .cache
        .single_flight(&lock_key, || async {
            let fkey = crate::http::play::failed_release_key(&target.download_url);
            let Some(mark) = state.cache.get_string(redis_url, &fkey).await else {
                return check_one(state, redis_url, target).await;
            };
            if crate::http::play::is_permanent_mark(&mark) {
                return None;
            }
            let verdict = check(state, redis_url, target, true).await;
            let unchanged =
                state.cache.get_string(redis_url, &fkey).await.as_deref() == Some(mark.as_str());
            if unchanged {
                match verdict {
                    Some(AVAIL_OK) => {
                        state.cache.del(redis_url, &fkey).await;
                        tracing::info!(
                            hash = %target.hash,
                            "[Availability] release is available; cleared failure mark"
                        );
                    }
                    Some(AVAIL_MISSING) => {
                        state
                            .cache
                            .set_string(
                                redis_url,
                                &fkey,
                                crate::http::play::missing_message(),
                                24 * 3600,
                            )
                            .await;
                    }
                    _ => {}
                }
            }
            verdict
        })
        .await
}

/// Start rechecks in the background, at most once per minute per release.
pub fn schedule_rechecks(state: Arc<AppState>, redis_url: String, targets: Vec<CheckTarget>) {
    if !check_enabled() || targets.is_empty() {
        return;
    }
    static RECENT: OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    > = OnceLock::new();
    let recent = RECENT.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()));
    let mut targets_to_run = Vec::new();
    {
        let mut map = recent.lock().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        map.retain(|_, t| now.duration_since(*t) < Duration::from_secs(60));
        for t in targets {
            // Integration tests use separate in-process apps; key by database address as well.
            let key = format!("{:p}:{}", Arc::as_ptr(&state.db), t.hash);
            if let std::collections::hash_map::Entry::Vacant(e) = map.entry(key) {
                e.insert(now);
                targets_to_run.push(t);
            }
        }
    }
    for target in targets_to_run {
        let state = state.clone();
        let redis_url = redis_url.clone();
        let sem = limiter().clone();
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            recheck_failure(&state, &redis_url, &target).await;
        });
    }
}
