//! Classify playback failures and return fallback video.

use crate::AppState;
use axum::{
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::Response,
};
use std::time::Duration;

pub(super) fn playback_error() -> Response {
    client_failure(
        "Could not start playback on the streaming server. Choose another release or try again.",
    )
}

pub(super) const FAILED_RELEASE_TTL: u64 = 24 * 3600;
pub(super) const PLAYBACK_START_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) fn failed_key(download_url: &str) -> String {
    format!(
        "usenet-rs:playback-failed:{}",
        crate::cache::md5_hex(download_url)
    )
}

pub(super) fn failure(method: &Method, headers: &HeaderMap, message: &str) -> Response {
    let mut resp = crate::http::failure_video::serve_failure_video(method, headers, message);
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp.headers_mut().insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Length, Content-Range, Accept-Ranges, X-NzbDav-Failure"),
    );
    resp
}

pub(super) fn failure_message(code: &str) -> &'static str {
    match code {
        "missing-article" => "This release is missing Usenet articles. Choose another release.",
        "unsupported-release" => {
            "This release uses an unsupported archive. Choose another release."
        }
        "yenc-error" => "This release contains corrupted Usenet data. Choose another release.",
        "rar-error" => "This release has an unreadable RAR archive. Choose another release.",
        _ => "Could not play this release. Choose another release or try again.",
    }
}

pub(super) fn classify_failure(
    status: StatusCode,
    upstream_code: &str,
    body: &str,
) -> Option<&'static str> {
    match upstream_code {
        "missing-article" => return Some("missing-article"),
        "unsupported-release" => return Some("unsupported-release"),
        "yenc-error" => return Some("yenc-error"),
        "rar-error" => return Some("rar-error"),
        _ => {}
    }
    let lower = body.to_ascii_lowercase();
    if lower.contains("nntp article not found") {
        Some("missing-article")
    } else if status == StatusCode::UNPROCESSABLE_ENTITY || lower.contains("compressed rar") {
        Some("unsupported-release")
    } else {
        None
    }
}

pub(super) fn safe_error(s: &str) -> String {
    s.split_whitespace()
        .map(|w| if w.contains("://") { "<redacted>" } else { w })
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(600)
        .collect()
}

tokio::task_local! {
    pub(super) static RELEASE: String;
}

pub(super) async fn upstream_failure(state: &AppState, upstream: reqwest::Response) -> Response {
    let status = upstream.status();
    let header_code = upstream
        .headers()
        .get("x-nzb-error")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let mut body = Vec::new();
    let mut stream = upstream.bytes_stream();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        use futures_util::StreamExt;
        while let Some(Ok(chunk)) = stream.next().await {
            let take = chunk.len().min(4096 - body.len());
            body.extend_from_slice(&chunk[..take]);
            if body.len() >= 4096 {
                break;
            }
        }
    })
    .await;
    let body = String::from_utf8_lossy(&body);
    let code = classify_failure(status, &header_code, &body).unwrap_or("read-error");
    let message = failure_message(code);
    let (method, headers) = CLIENT.with(|c| c.clone());
    let redis_url = state.cfg.redis_url();
    let release = RELEASE.with(|r| r.clone());
    let permanent = matches!(
        code,
        "missing-article" | "unsupported-release" | "yenc-error" | "rar-error"
    );
    if permanent {
        state
            .cache
            .set_string(
                &redis_url,
                &failed_key(&release),
                message,
                FAILED_RELEASE_TTL,
            )
            .await;
    }
    tracing::warn!(
        status = status.as_u16(),
        code,
        release = %crate::cache::md5_hex(&release),
        detail = %safe_error(&body),
        cached = permanent,
        "Playback: streaming server error"
    );
    failure(&method, &headers, message)
}

tokio::task_local! {
    pub(super) static CLIENT: (Method, HeaderMap);
}

pub(super) fn client_failure(message: &str) -> Response {
    CLIENT.with(|(method, headers)| failure(method, headers, message))
}

pub(crate) fn failed_release_key(download_url: &str) -> String {
    failed_key(download_url)
}

pub(super) async fn record_midstream_failure(state: &AppState, release: &str, detail: &str) {
    let redis_url = state.cfg.redis_url();
    // An interrupted upstream body does not identify the cause; recheck before hiding it.
    let msg = "This release stopped streaming unexpectedly. Choose another release or try again.";
    state
        .cache
        .set_string(&redis_url, &failed_key(release), msg, FAILED_RELEASE_TTL)
        .await;
    tracing::warn!(
        release = %crate::cache::md5_hex(release),
        detail = %safe_error(detail),
        "Playback: mid-stream upstream error; marked release failed"
    );
}

pub(crate) fn is_permanent_mark(mark: &str) -> bool {
    let permanent = [
        "missing-article",
        "unsupported-release",
        "yenc-error",
        "rar-error",
    ];
    permanent
        .iter()
        .any(|c| mark == *c || mark == failure_message(c))
        || matches!(mark, "430" | "sample-only" | "no-video" | "missing")
}

pub(crate) async fn record_played(state: &AppState, release: &str) {
    let redis_url = state.cfg.redis_url();
    let key = crate::cache::keys::played(&crate::cache::md5_hex(release));
    if state.cache.get_string(&redis_url, &key).await.is_none() {
        state
            .cache
            .set_string(&redis_url, &key, "1", crate::cache::STREAM_TTL_SEC)
            .await;
    }
}

pub(crate) fn missing_message() -> &'static str {
    failure_message("missing-article")
}
