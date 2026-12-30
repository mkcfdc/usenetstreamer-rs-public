//! Fallback failure video, matching Deno's streamFailureVideo response.

use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};

const FAILURE_VIDEO: &[u8] = include_bytes!("../../assets/failure_video.mp4");

pub async fn failure_video_handler(method: axum::http::Method, headers: HeaderMap) -> Response {
    serve_failure_video(&method, &headers, "NZB playback failed")
}

pub fn serve_failure_video(
    method: &axum::http::Method,
    req_headers: &HeaderMap,
    message: &str,
) -> Response {
    let size = FAILURE_VIDEO.len();
    let safe: String = message
        .chars()
        .map(|c| {
            if c == '\r' || c == '\n' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .take(500)
        .collect();

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
    headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    if let Ok(v) = HeaderValue::from_str(&safe) {
        headers.insert("x-nzbdav-failure", v);
    }

    if method == axum::http::Method::HEAD {
        headers.insert(
            header::CONTENT_LENGTH,
            HeaderValue::from_str(&size.to_string()).unwrap(),
        );
        return (StatusCode::OK, headers).into_response();
    }

    let mut start = 0usize;
    let mut end = size - 1;
    let mut status = StatusCode::OK;
    if let Some(range) = req_headers.get(header::RANGE).and_then(|v| v.to_str().ok()) {
        if let Some(spec) = range.strip_prefix("bytes=") {
            let mut parts = spec.splitn(2, '-');
            let a = parts.next().unwrap_or("");
            let b = parts.next().unwrap_or("");
            if !a.is_empty() {
                start = a.parse().unwrap_or(0);
                if !b.is_empty() {
                    end = b.parse().unwrap_or(end);
                }
            } else if !b.is_empty() {
                let suffix: usize = b.parse().unwrap_or(0);
                start = size.saturating_sub(suffix);
            }
            if start >= size || start > end {
                headers.insert(
                    header::CONTENT_RANGE,
                    HeaderValue::from_str(&format!("bytes */{}", size)).unwrap(),
                );
                return (StatusCode::RANGE_NOT_SATISFIABLE, headers).into_response();
            }
            end = end.min(size - 1);
            status = StatusCode::PARTIAL_CONTENT;
            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {}-{}/{}", start, end, size)).unwrap(),
            );
        }
    }

    let slice = &FAILURE_VIDEO[start..=end];
    headers.insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&slice.len().to_string()).unwrap(),
    );
    (status, headers, Body::from(slice.to_vec())).into_response()
}
