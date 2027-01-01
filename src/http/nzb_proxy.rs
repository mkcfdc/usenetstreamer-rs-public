//! Server-side NZB fetch proxy (/nzb/<opaque-token>.nzb and /nzb/proxy/<hash>.nzb).
//! Fetches NZBs from indexers server-side so indexer API keys never leave the add-on.
//! Caches downloaded NZB bodies and backs off indexers on HTTP 429.

use crate::cache::{keys, md5_hex, NZB_BODY_TTL_SEC, RESOLVED_NZB_TTL_SEC};
use crate::http::stream::StoredStreamMeta;
use crate::nzbcheck::report_nzb_failure;
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use std::sync::Arc;
use std::time::Duration;

const MAX_NZB_BYTES: usize = 32 * 1024 * 1024; // 32 MiB cap
const DEFAULT_MAX_CACHED_NZB_BYTES: usize = 4 * 1024 * 1024; // 4 MiB cache cap per NZB

fn max_cached_nzb_bytes() -> usize {
    std::env::var("NZB_CACHE_MAX_BYTES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .map(|n| n.min(MAX_NZB_BYTES))
        .unwrap_or(DEFAULT_MAX_CACHED_NZB_BYTES)
}

/// Resolve the shared indexer rate-limit key matching `newznab/client.rs`.
pub(crate) fn indexer_limit_key(
    state: &AppState,
    indexer_name: Option<&str>,
    download_url: &str,
) -> Option<(String, String)> {
    let indexers = state.db.get_enabled_indexers();
    if let Some(name) = indexer_name {
        if let Some(idx) = indexers.iter().find(|i| i.name.eq_ignore_ascii_case(name)) {
            let key = format!("newznab:{}:{}/api", idx.id, idx.url.trim_end_matches('/'));
            return Some((idx.name.clone(), key));
        }
    }
    let dl_host = url::Url::parse(download_url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()));
    if let Some(host) = dl_host {
        if let Some(idx) = indexers.iter().find(|i| {
            url::Url::parse(&i.url)
                .ok()
                .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
                .as_deref()
                == Some(host.as_str())
        }) {
            let key = format!("newznab:{}:{}/api", idx.id, idx.url.trim_end_matches('/'));
            return Some((idx.name.clone(), key));
        }
    }
    None
}

pub async fn nzb_token_proxy_handler(
    State(state): State<Arc<AppState>>,
    Path(token_nzb): Path<String>,
) -> Response {
    let token = token_nzb.strip_suffix(".nzb").unwrap_or(&token_nzb);
    if token.is_empty() || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, "Invalid NZB token").into_response();
    }
    let redis_url = state.cfg.redis_url();
    let Some(download_url) = state
        .cache
        .get_string(&redis_url, &keys::nzb_token(token))
        .await
    else {
        return (StatusCode::NOT_FOUND, "Unknown or expired NZB token").into_response();
    };
    let hash = md5_hex(&download_url);
    let meta = state
        .cache
        .get_json::<StoredStreamMeta>(&redis_url, &keys::stream(&hash))
        .await;
    fetch_and_proxy_nzb(
        &state,
        &redis_url,
        &hash,
        &download_url,
        meta.as_ref().map(|m| m.indexer.as_str()),
    )
    .await
}

pub async fn nzb_hash_proxy_handler(
    State(state): State<Arc<AppState>>,
    Path(hash_nzb): Path<String>,
) -> Response {
    let hash = hash_nzb.strip_suffix(".nzb").unwrap_or(&hash_nzb);
    if hash.is_empty() {
        return (StatusCode::BAD_REQUEST, "Missing hash").into_response();
    }
    let redis_url = state.cfg.redis_url();
    let Some(meta) = state
        .cache
        .get_json::<StoredStreamMeta>(&redis_url, &keys::stream(hash))
        .await
    else {
        return (StatusCode::NOT_FOUND, "Unknown NZB hash or invalid record").into_response();
    };
    if meta.download_url.is_empty() {
        return (StatusCode::NOT_FOUND, "Unknown NZB hash or invalid record").into_response();
    }
    fetch_and_proxy_nzb(
        &state,
        &redis_url,
        hash,
        &meta.download_url,
        Some(meta.indexer.as_str()),
    )
    .await
}

pub(crate) const LARGE_NZB_CACHE_BYTES: u32 = 32 * 1024 * 1024;

pub(crate) async fn cached_nzb(
    state: &AppState,
    redis_url: &str,
    id: &str,
) -> Option<bytes::Bytes> {
    if let Some(cached_b64) = state.cache.get_string(redis_url, &keys::nzb_body(id)).await {
        if let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(cached_b64) {
            return Some(bytes::Bytes::from(decoded));
        }
    }
    state.large_nzbs.get(id).await
}

/// User-initiated NZB download. Not limited by the background budget.
pub(crate) async fn fetch_nzb_bytes(
    state: &AppState,
    redis_url: &str,
    id: &str,
    download_url: &str,
    indexer_name: Option<&str>,
) -> Result<(bytes::Bytes, String), (StatusCode, String)> {
    fetch_deduped(state, redis_url, id, download_url, indexer_name, false).await
}

pub(crate) async fn fetch_nzb_background(
    state: &AppState,
    redis_url: &str,
    id: &str,
    download_url: &str,
    indexer_name: Option<&str>,
) -> Result<(bytes::Bytes, String), (StatusCode, String)> {
    fetch_deduped(state, redis_url, id, download_url, indexer_name, true).await
}

/// Coalesce downloads of the same NZB. A waiter rechecks the cache after the
/// current download finishes.
async fn fetch_deduped(
    state: &AppState,
    redis_url: &str,
    id: &str,
    download_url: &str,
    indexer_name: Option<&str>,
    background: bool,
) -> Result<(bytes::Bytes, String), (StatusCode, String)> {
    if let Some(cached) = cached_nzb(state, redis_url, id).await {
        return Ok((cached, "application/x-nzb".to_string()));
    }
    let lock = format!("nzb-download:{}", id);
    state
        .cache
        .single_flight(&lock, || async {
            if background {
                // Avoid repeating a download that just failed for all waiting checks.
                if state.nzb_background_failures.get(id).await.is_some() {
                    return Err((
                        StatusCode::BAD_GATEWAY,
                        "Recent background NZB download failed".to_string(),
                    ));
                }
            }
            let result =
                fetch_nzb_inner(state, redis_url, id, download_url, indexer_name, background).await;
            if background {
                if let Err((code, _)) = &result {
                    // A budget refusal is not an upstream failure.
                    if *code != StatusCode::TOO_MANY_REQUESTS {
                        state
                            .nzb_background_failures
                            .insert(id.to_string(), ())
                            .await;
                    }
                }
            }
            result
        })
        .await
}

/// Fetch NZB bytes from cache or upstream indexer, enforcing indexer 429 backoff
/// and caching bodies up to `NZB_CACHE_MAX_BYTES`.
async fn fetch_nzb_inner(
    state: &AppState,
    redis_url: &str,
    id: &str,
    download_url: &str,
    indexer_name: Option<&str>,
    background: bool,
) -> Result<(bytes::Bytes, String), (StatusCode, String)> {
    if let Some(cached) = cached_nzb(state, redis_url, id).await {
        return Ok((cached, "application/x-nzb".to_string()));
    }

    let limit_info = indexer_limit_key(state, indexer_name, download_url);
    if let Some((ref name, ref limit_key)) = limit_info {
        if crate::indexer::status::blocked(limit_key) {
            tracing::warn!(
                indexer = %name,
                "[NZB Proxy] skipping NZB download; indexer is in rate-limit backoff"
            );
            return Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Indexer is currently rate limited".to_string(),
            ));
        }
    }

    let resolved_key = keys::stream_resolved(id);
    let target = state
        .cache
        .get_string(redis_url, &resolved_key)
        .await
        .unwrap_or_else(|| download_url.to_string());

    let budget_key =
        crate::db::BudgetKey::resolve(&state.db, indexer_name, download_url, Some(&target));
    if background {
        if let Err(reason) = state.db.reserve_background_nzb(&budget_key) {
            return Err((StatusCode::TOO_MANY_REQUESTS, reason));
        }
    } else {
        state.db.record_playback_nzb(&budget_key);
    }

    let resp = match state
        .http_no_redirect
        .get(&target)
        .timeout(Duration::from_secs(20))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("[NZB Proxy] upstream fetch error: {}", e.without_url());
            report_proxy_failure(state, redis_url, id, "upstream fetch error").await;
            return Err((
                StatusCode::BAD_GATEWAY,
                "Upstream NZB fetch failed".to_string(),
            ));
        }
    };

    state
        .db
        .record_indexer_limits(&budget_key, crate::db::parse_limits(resp.headers(), None));
    let final_resp = if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        let Some(loc) = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
        else {
            return Err((
                StatusCode::BAD_GATEWAY,
                "Redirect missing Location header".to_string(),
            ));
        };
        let abs = match url::Url::parse(&target).and_then(|base| base.join(loc)) {
            Ok(u) => u.to_string(),
            Err(_) => {
                return Err((StatusCode::BAD_GATEWAY, "Invalid redirect URL".to_string()));
            }
        };
        state
            .cache
            .set_string(redis_url, &resolved_key, &abs, RESOLVED_NZB_TTL_SEC)
            .await;
        if background {
            let redirect_key =
                crate::db::BudgetKey::resolve(&state.db, indexer_name, download_url, Some(&abs));
            if redirect_key.in_backoff() {
                return Err((
                    StatusCode::TOO_MANY_REQUESTS,
                    "Indexer is currently rate limited".to_string(),
                ));
            }
        }
        drop(resp);
        match state
            .http
            .get(&abs)
            .timeout(Duration::from_secs(20))
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!("[NZB Proxy] redirect fetch error: {}", e.without_url());
                return Err((
                    StatusCode::BAD_GATEWAY,
                    "Upstream NZB fetch failed".to_string(),
                ));
            }
        }
    } else {
        if resp.status() == StatusCode::OK {
            state
                .cache
                .set_string(redis_url, &resolved_key, &target, RESOLVED_NZB_TTL_SEC)
                .await;
        }
        resp
    };

    let final_headers = final_resp.headers().clone();
    if !final_resp.status().is_success() {
        state
            .db
            .record_indexer_limits(&budget_key, crate::db::parse_limits(&final_headers, None));
        let code = final_resp.status();
        if code == StatusCode::TOO_MANY_REQUESTS {
            if let Some((ref name, ref limit_key)) = limit_info {
                let secs =
                    crate::indexer::status::rate_limited(Some(final_resp.headers()), limit_key);
                tracing::warn!(
                    indexer = %name,
                    backoff_sec = secs,
                    "[NZB Proxy] indexer returned HTTP 429 on NZB download; backing off"
                );
            }
        }
        if matches!(code.as_u16(), 401 | 403 | 404 | 410) {
            state.cache.del(redis_url, &resolved_key).await;
        }
        if code != StatusCode::TOO_MANY_REQUESTS {
            report_proxy_failure(
                state,
                redis_url,
                id,
                &format!("indexer HTTP {}", code.as_u16()),
            )
            .await;
        }
        return Err((
            code,
            format!("Upstream indexer returned HTTP {}", code.as_u16()),
        ));
    }

    let ctype = final_resp
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.is_empty() && *s != "application/octet-stream")
        .unwrap_or("application/x-nzb")
        .to_string();

    let body = match read_nzb_body(final_resp).await {
        Ok(b) => b,
        Err(NzbReadError::TooLarge) => {
            return Err((
                StatusCode::BAD_GATEWAY,
                "NZB exceeds size limit".to_string(),
            ));
        }
        Err(NzbReadError::Read(e)) => {
            tracing::warn!("[NZB Proxy] read body error: {}", e.without_url());
            return Err((
                StatusCode::BAD_GATEWAY,
                "Failed to read NZB body".to_string(),
            ));
        }
    };

    // Limits may be present in a small error document returned instead of an NZB.
    let error_doc = if body.len() < 16_384 && !body.windows(4).any(|w| w == b"<nzb") {
        std::str::from_utf8(&body).ok()
    } else {
        None
    };
    state.db.record_indexer_limits(
        &budget_key,
        crate::db::parse_limits(&final_headers, error_doc),
    );
    if background {
        if let Some(doc) = error_doc {
            if let Some((code, desc)) = crate::indexer::newznab::budget_xml_error(doc) {
                if code == "429"
                    || code == "500" && crate::indexer::status::is_limit_text(&desc)
                    || crate::indexer::status::is_limit_text(&desc)
                {
                    for k in &budget_key.backoff {
                        crate::indexer::status::rate_limited(Some(&final_headers), k);
                    }
                }
                // Do not cache an error document as an NZB.
                return Err((
                    StatusCode::BAD_GATEWAY,
                    "Indexer returned an error instead of an NZB".to_string(),
                ));
            }
        }
    }

    if body.len() > max_cached_nzb_bytes() && body.len() <= LARGE_NZB_CACHE_BYTES as usize {
        state.large_nzbs.insert(id.to_string(), body.clone()).await;
    }

    if !body.is_empty() && body.len() <= max_cached_nzb_bytes() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(&body);
        state
            .cache
            .set_string(redis_url, &keys::nzb_body(id), &encoded, NZB_BODY_TTL_SEC)
            .await;
    }

    state
        .cache
        .set_string(redis_url, &keys::ready(id), "1", RESOLVED_NZB_TTL_SEC)
        .await;

    Ok((body, ctype))
}

async fn fetch_and_proxy_nzb(
    state: &AppState,
    redis_url: &str,
    id: &str,
    download_url: &str,
    indexer_name: Option<&str>,
) -> Response {
    let (body, ctype) =
        match fetch_nzb_bytes(state, redis_url, id, download_url, indexer_name).await {
            Ok(v) => v,
            Err((code, msg)) => return (code, msg).into_response(),
        };

    let mut headers = HeaderMap::new();
    if let Ok(v) = HeaderValue::from_str(&ctype) {
        headers.insert(header::CONTENT_TYPE, v);
    }
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{}.nzb\"", id)) {
        headers.insert(header::CONTENT_DISPOSITION, v);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );

    (StatusCode::OK, headers, body).into_response()
}

enum NzbReadError {
    TooLarge,
    Read(reqwest::Error),
}

/// Collect an NZB incrementally, stopping as soon as it exceeds the size limit.
/// A single upstream chunk is forwarded without copying.
async fn read_nzb_body(mut resp: reqwest::Response) -> Result<bytes::Bytes, NzbReadError> {
    let hint = resp.content_length().unwrap_or(0);
    if hint > MAX_NZB_BYTES as u64 {
        return Err(NzbReadError::TooLarge);
    }
    let mut first: Option<bytes::Bytes> = None;
    let mut buf: Option<bytes::BytesMut> = None;
    while let Some(chunk) = resp.chunk().await.map_err(NzbReadError::Read)? {
        if chunk.is_empty() {
            continue;
        }
        let len = buf
            .as_ref()
            .map_or_else(|| first.as_ref().map_or(0, |b| b.len()), |b| b.len());
        if chunk.len() > MAX_NZB_BYTES - len {
            return Err(NzbReadError::TooLarge);
        }
        if let Some(b) = buf.as_mut() {
            b.extend_from_slice(&chunk);
        } else if let Some(prev) = first.take() {
            let capacity = (hint as usize).max(prev.len() + chunk.len());
            let mut b = bytes::BytesMut::with_capacity(capacity);
            b.extend_from_slice(&prev);
            b.extend_from_slice(&chunk);
            buf = Some(b);
        } else {
            first = Some(chunk);
        }
    }
    Ok(buf
        .map(bytes::BytesMut::freeze)
        .or(first)
        .unwrap_or_default())
}

async fn report_proxy_failure(state: &AppState, redis_url: &str, hash: &str, message: &str) {
    let Some(meta) = state
        .cache
        .get_json::<StoredStreamMeta>(redis_url, &keys::stream(hash))
        .await
    else {
        return;
    };
    report_nzb_failure(&state.http, &state.cfg, &meta.indexer, &meta.guid, message).await;
}
