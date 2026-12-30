//! Server-side NZB fetch proxy (/nzb/<opaque-token>.nzb and /nzb/proxy/<hash>.nzb).
//! Fetches NZBs from indexers server-side so indexer API keys never leave the add-on.

use crate::cache::{keys, md5_hex, RESOLVED_NZB_TTL_SEC};
use crate::http::stream::StoredStreamMeta;
use crate::nzbcheck::report_nzb_failure;
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use std::time::Duration;

const MAX_NZB_BYTES: usize = 32 * 1024 * 1024; // 32 MiB cap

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
    fetch_and_proxy_nzb(&state, &redis_url, &hash, &download_url).await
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
    fetch_and_proxy_nzb(&state, &redis_url, hash, &meta.download_url).await
}

async fn fetch_and_proxy_nzb(
    state: &AppState,
    redis_url: &str,
    id: &str,
    download_url: &str,
) -> Response {
    let resolved_key = keys::stream_resolved(id);
    let target = state
        .cache
        .get_string(redis_url, &resolved_key)
        .await
        .unwrap_or_else(|| download_url.to_string());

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
            return (StatusCode::BAD_GATEWAY, "Upstream NZB fetch failed").into_response();
        }
    };

    let final_resp = if matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
        let Some(loc) = resp
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
        else {
            return (StatusCode::BAD_GATEWAY, "Redirect missing Location header").into_response();
        };
        let abs = match url::Url::parse(&target).and_then(|base| base.join(loc)) {
            Ok(u) => u.to_string(),
            Err(_) => return (StatusCode::BAD_GATEWAY, "Invalid redirect URL").into_response(),
        };
        state
            .cache
            .set_string(redis_url, &resolved_key, &abs, RESOLVED_NZB_TTL_SEC)
            .await;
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
                return (StatusCode::BAD_GATEWAY, "Upstream NZB fetch failed").into_response();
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

    if !final_resp.status().is_success() {
        let code = final_resp.status();
        if matches!(code.as_u16(), 401 | 403 | 404 | 410) {
            state.cache.del(redis_url, &resolved_key).await;
        }
        report_proxy_failure(
            state,
            redis_url,
            id,
            &format!("indexer HTTP {}", code.as_u16()),
        )
        .await;
        return (
            code,
            format!("Upstream indexer returned HTTP {}", code.as_u16()),
        )
            .into_response();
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
            return (StatusCode::BAD_GATEWAY, "NZB exceeds size limit").into_response()
        }
        Err(NzbReadError::Read(e)) => {
            tracing::warn!("[NZB Proxy] read body error: {}", e.without_url());
            return (StatusCode::BAD_GATEWAY, "Failed to read NZB body").into_response();
        }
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

    state
        .cache
        .set_string(redis_url, &keys::ready(id), "1", RESOLVED_NZB_TTL_SEC)
        .await;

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
