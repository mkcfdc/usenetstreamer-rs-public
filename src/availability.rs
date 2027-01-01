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
    if !check_enabled() {
        return None;
    }
    let avail_key = keys::availability(&target.hash);
    if let Some(existing) = state.cache.get_string(redis_url, &avail_key).await {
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
    let verdict = if parsed.available && parsed.checked > 0 {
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
