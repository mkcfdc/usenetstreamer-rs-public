//! Per-search failure tracking and per-indexer rate-limit backoff.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[derive(Default)]
struct TrackState {
    any_failed: AtomicBool,
    any_succeeded: AtomicBool,
    cacheable_partial: AtomicBool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SearchOutcome {
    pub all_succeeded: bool,
    pub any_succeeded: bool,
    pub cacheable_partial: bool,
}

tokio::task_local! {
    static TRACKER: Arc<TrackState>;
}

pub(crate) fn mark_failed() {
    let _ = TRACKER.try_with(|t| t.any_failed.store(true, Ordering::SeqCst));
}

pub(crate) fn mark_succeeded() {
    let _ = TRACKER.try_with(|t| t.any_succeeded.store(true, Ordering::SeqCst));
}

pub(crate) fn mark_cacheable_partial() {
    let _ = TRACKER.try_with(|t| t.cacheable_partial.store(true, Ordering::SeqCst));
}

pub(crate) async fn track<F: std::future::Future>(f: F) -> (F::Output, bool) {
    let (out, outcome) = track_outcome(f).await;
    (out, outcome.all_succeeded)
}

pub(crate) async fn track_outcome<F: std::future::Future>(f: F) -> (F::Output, SearchOutcome) {
    let tracker = Arc::new(TrackState::default());
    let out = TRACKER.scope(tracker.clone(), f).await;
    let failed = tracker.any_failed.load(Ordering::SeqCst);
    let succeeded = tracker.any_succeeded.load(Ordering::SeqCst);
    let cacheable_partial = tracker.cacheable_partial.load(Ordering::SeqCst);
    (
        out,
        SearchOutcome {
            all_succeeded: !failed,
            any_succeeded: succeeded || !failed,
            cacheable_partial,
        },
    )
}

#[derive(Clone, Copy)]
struct Backoff {
    until: Instant,
    strikes: u32,
}

fn backoffs() -> &'static Mutex<HashMap<String, Backoff>> {
    static MAP: OnceLock<Mutex<HashMap<String, Backoff>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn error_streaks() -> &'static Mutex<HashMap<String, u32>> {
    static MAP: OnceLock<Mutex<HashMap<String, u32>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

const PERSISTENT_ERROR_THRESHOLD: u32 = 3;

static PERSIST_PATH: OnceLock<std::path::PathBuf> = OnceLock::new();

#[derive(serde::Serialize, serde::Deserialize)]
struct SavedBackoff {
    until_ms: i64,
    strikes: u32,
}

/// Load rate limits recorded before a restart and persist future changes.
pub fn init_persistence(path: std::path::PathBuf) {
    let mut map = backoffs().lock().unwrap_or_else(|e| e.into_inner());
    if PERSIST_PATH.set(path.clone()).is_err() {
        return;
    }
    let Ok(data) = std::fs::read(&path) else {
        return;
    };
    let Ok(saved) = serde_json::from_slice::<HashMap<String, SavedBackoff>>(&data) else {
        tracing::warn!("Could not read saved indexer backoff state");
        return;
    };
    let wall = chrono::Utc::now().timestamp_millis();
    let now = Instant::now();
    for (key, b) in saved {
        let delta = b.until_ms - wall;
        if delta > 0 {
            let ms = (delta as u64).min(7 * 86400 * 1000);
            map.insert(
                key,
                Backoff {
                    until: now + Duration::from_millis(ms),
                    strikes: b.strikes,
                },
            );
        }
    }
}

fn persist(map: &HashMap<String, Backoff>) {
    let Some(path) = PERSIST_PATH.get() else {
        return;
    };
    let now = Instant::now();
    let wall = chrono::Utc::now().timestamp_millis();
    let saved: HashMap<&String, SavedBackoff> = map
        .iter()
        .filter(|(_, b)| b.until > now)
        .map(|(k, b)| {
            (
                k,
                SavedBackoff {
                    until_ms: wall + b.until.duration_since(now).as_millis() as i64,
                    strikes: b.strikes,
                },
            )
        })
        .collect();
    let result = (|| -> std::io::Result<()> {
        use std::io::Write;
        let tmp = path.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(&serde_json::to_vec(&saved)?)?;
        std::fs::rename(tmp, path)
    })();
    if result.is_err() {
        tracing::warn!("Could not save indexer backoff state");
    }
}

/// True when the indexer is backed off for at least 60 seconds (e.g. a long 429 or
/// persistent-error backoff), so healthy indexers' results are safe to cache.
pub(crate) fn in_long_backoff(key: &str) -> bool {
    let map = backoffs().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    map.get(key)
        .is_some_and(|b| b.until > now && b.until.duration_since(now) >= Duration::from_secs(60))
}

pub(crate) fn blocked(key: &str) -> bool {
    let mut map = backoffs().lock().unwrap_or_else(|e| e.into_inner());
    match map.get(key).copied() {
        Some(b) if b.until > Instant::now() => true,
        Some(b) if Instant::now().duration_since(b.until) > Duration::from_secs(6 * 3600) => {
            map.remove(key);
            false
        }
        _ => false,
    }
}

pub(crate) fn clear(key: &str) {
    error_streaks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
    let mut map = backoffs().lock().unwrap_or_else(|e| e.into_inner());
    // A concurrent successful request must not cancel a newer rate limit.
    if map.get(key).is_some_and(|b| b.until <= Instant::now()) {
        map.remove(key);
    }
}

/// Record a non-rate-limit failure. After `PERSISTENT_ERROR_THRESHOLD` consecutive
/// failures, places the indexer into exponential backoff (15 min .. 2 hours).
/// Returns `Some(secs)` if backoff was triggered.
pub(crate) fn record_error(key: &str) -> Option<u64> {
    let count = {
        let mut streaks = error_streaks().lock().unwrap_or_else(|e| e.into_inner());
        let entry = streaks.entry(key.to_string()).or_insert(0);
        *entry = entry.saturating_add(1);
        *entry
    };
    if count < PERSISTENT_ERROR_THRESHOLD {
        return None;
    }
    let now = Instant::now();
    let mut map = backoffs().lock().unwrap_or_else(|e| e.into_inner());
    let strikes = map
        .get(key)
        .map(|b| b.strikes.saturating_add(1))
        .unwrap_or(0);
    let secs = (15 * 60u64)
        .saturating_mul(1u64 << strikes.min(3))
        .min(2 * 3600);
    let mut until = now + Duration::from_secs(secs);
    if let Some(old) = map.get(key) {
        until = until.max(old.until);
    }
    map.insert(key.to_string(), Backoff { until, strikes });
    persist(&map);
    Some(until.duration_since(now).as_secs())
}

pub(crate) fn rate_limited(headers: Option<&reqwest::header::HeaderMap>, key: &str) -> u64 {
    let retry = headers
        .and_then(|h| h.get(reqwest::header::RETRY_AFTER))
        .and_then(|v| v.to_str().ok())
        .and_then(|v| {
            let v = v.trim();
            v.parse::<u64>().ok().or_else(|| {
                chrono::DateTime::parse_from_rfc2822(v).ok().map(|d| {
                    (d.with_timezone(&chrono::Utc) - chrono::Utc::now())
                        .num_seconds()
                        .max(0) as u64
                })
            })
        });
    let now = Instant::now();
    let mut map = backoffs().lock().unwrap_or_else(|e| e.into_inner());
    let strikes = map
        .get(key)
        .map(|b| b.strikes.saturating_add(1))
        .unwrap_or(0);
    let exponential = (15 * 60u64)
        .saturating_mul(1u64 << strikes.min(5))
        .min(6 * 3600);
    let secs = retry.unwrap_or(exponential).clamp(1, 7 * 86400);
    let mut until = now + Duration::from_secs(secs);
    if let Some(old) = map.get(key) {
        until = until.max(old.until);
    }
    map.insert(key.to_string(), Backoff { until, strikes });
    persist(&map);
    until.duration_since(now).as_secs()
}

pub(crate) fn is_limit_text(s: &str) -> bool {
    let s = s.to_ascii_lowercase();
    [
        "request limit",
        "rate limit",
        "rate-limit",
        "too many requests",
        "api limit",
        "limit reached",
        "limit exceeded",
        "download limit",
        "quota exceeded",
        "quota reached",
    ]
    .iter()
    .any(|p| s.contains(p))
}

// Successful individual responses from an otherwise incomplete search.
// Keeping these avoids spending the healthy indexers' quotas on every retry.
type PartialCache = Mutex<HashMap<String, (Instant, Vec<super::SearchResult>)>>;

fn partials() -> &'static PartialCache {
    static MAP: OnceLock<PartialCache> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn partial_get(key: &str) -> Option<Vec<super::SearchResult>> {
    let mut map = partials().lock().unwrap_or_else(|e| e.into_inner());
    match map.get(key) {
        Some((until, items)) if *until > Instant::now() => Some(items.clone()),
        Some(_) => {
            map.remove(key);
            None
        }
        None => None,
    }
}

pub(crate) fn partial_put(key: &str, items: &[super::SearchResult]) {
    let mut map = partials().lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    if map.get(key).is_some_and(|(until, _)| *until > now) {
        return;
    }
    map.retain(|_, (until, _)| *until > now);
    if map.len() >= 1000 {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, (until, _))| *until)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(
        key.to_string(),
        (
            now + Duration::from_secs(crate::cache::SEARCH_TTL_SEC),
            items.to_vec(),
        ),
    );
}

pub(crate) fn partial_remove(key: &str) {
    partials()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(key);
}

pub(crate) fn failed() -> Vec<super::SearchResult> {
    mark_failed();
    Vec::new()
}

pub(crate) fn http_failure(
    provider: &str,
    key: &str,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) {
    if status.as_u16() == 429 {
        let secs = rate_limited(Some(headers), key);
        tracing::warn!(
            "[{}] Rate limited; backing off for {} seconds",
            provider,
            secs
        );
    } else {
        tracing::warn!("[{}] HTTP {}", provider, status.as_u16());
    }
    mark_failed();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_independent_and_honors_retry_after() {
        let a = "unit-test-indexer-a";
        let b = "unit-test-indexer-b";
        assert_eq!(rate_limited(None, a), 900);
        assert!(blocked(a));
        assert!(!blocked(b));
        assert!(rate_limited(None, a) >= 1800);
        let mut h = reqwest::header::HeaderMap::new();
        h.insert(reqwest::header::RETRY_AFTER, "42".parse().unwrap());
        assert_eq!(rate_limited(Some(&h), b), 42);
        assert!(is_limit_text("Request limit reached"));
    }
}
