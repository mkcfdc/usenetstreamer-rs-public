//! Handle playback requests and forward media, ranges, or redirects.

use crate::cache::keys;
use crate::AppState;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use std::time::Duration;

use super::*;

pub async fn play_handler(
    state: State<Arc<AppState>>,
    token: Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let t = token.0.as_str();
    if t.is_empty() || t.len() > 128 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, "Invalid playback token").into_response();
    }
    let redis_url = state.cfg.redis_url();
    let Some(release) = state
        .cache
        .get_string(&redis_url, &keys::nzb_token(t))
        .await
    else {
        return (StatusCode::NOT_FOUND, "Unknown or expired playback token").into_response();
    };
    if let Some(message) = state
        .cache
        .get_string(&redis_url, &failed_key(&release))
        .await
    {
        return failure(&method, &headers, &message);
    }
    let inner = play_handler_inner(state.clone(), token, method.clone(), headers.clone());
    let result = RELEASE
        .scope(
            release,
            CLIENT.scope(
                (method.clone(), headers.clone()),
                tokio::time::timeout(PLAYBACK_START_TIMEOUT, inner),
            ),
        )
        .await;
    match result {
        Ok(resp) => resp,
        Err(_) => {
            tracing::warn!("Playback: timed out waiting for streaming server");
            failure(
                &method,
                &headers,
                "Playback timed out. Choose another release or try again.",
            )
        }
    }
}

pub(super) async fn play_handler_inner(
    State(state): State<Arc<AppState>>,
    Path(token): Path<String>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    if token.is_empty() || token.len() > 128 || !token.chars().all(|c| c.is_ascii_hexdigit()) {
        return (StatusCode::BAD_REQUEST, "Invalid playback token").into_response();
    }
    let redis_url = state.cfg.redis_url();
    if state
        .cache
        .get_string(&redis_url, &keys::nzb_token(&token))
        .await
        .is_none()
    {
        return (StatusCode::NOT_FOUND, "Unknown or expired playback token").into_response();
    }
    let server = setting(&state, "STREMIO_SERVER_URL", DEFAULT_SERVER_URL);
    if !valid_base(&server) {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Streaming server is not configured",
        )
            .into_response();
    }
    let public = setting(&state, "STREMIO_SERVER_PUBLIC_URL", "");
    let mode = setting(&state, "PLAYBACK_MODE", "redirect");
    let redirect = mode != "proxy" && valid_base(&public);

    if redirect {
        let key = match ensure_session(state.clone(), &token, &server).await {
            Ok(k) => k,
            Err(()) => match existing(&server, &token).await {
                Some(k) => k,
                None => return playback_error(),
            },
        };
        // Check that the release can be read before redirecting the player.
        let probe = match tokio::time::timeout(
            Duration::from_secs(30),
            proxy_request(&Method::HEAD, &HeaderMap::new(), &server, &key),
        )
        .await
        {
            Ok(Ok(r)) => r,
            _ => return playback_error(),
        };
        if !probe.status().is_success() {
            return upstream_failure(&state, probe).await;
        }
        let Ok(location) = HeaderValue::from_str(&stream_url(&public, &key)) else {
            return playback_error();
        };
        let mut resp = StatusCode::FOUND.into_response();
        resp.headers_mut().insert(header::LOCATION, location);
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        return resp;
    }

    let mut key = existing(&server, &token).await;
    let mut upstream = None;
    if let Some(k) = &key {
        match proxy_request(&method, &headers, &server, k).await {
            Ok(r) if r.status() == reqwest::StatusCode::NOT_FOUND => {
                sessions()
                    .lock()
                    .await
                    .remove(&format!("{}|{}", server, token));
                key = None;
            }
            Ok(r) => upstream = Some(r),
            Err(_) => return playback_error(),
        }
    }
    if key.is_none() {
        // Serialize session creation among concurrent requests.
        let lock_key = format!("play:{}|{}", server, token);
        let created = state
            .cache
            .single_flight(&lock_key, || async {
                if let Some(k) = existing(&server, &token).await {
                    Ok(k)
                } else {
                    create_session(state.clone(), &token, &server).await
                }
            })
            .await;
        let Ok(k) = created else {
            return playback_error();
        };
        match proxy_request(&method, &headers, &server, &k).await {
            Ok(r) => upstream = Some(r),
            Err(_) => return playback_error(),
        }
    }
    let Some(upstream) = upstream else {
        return playback_error();
    };
    let status = upstream.status();
    if !(status.is_success() || status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE) {
        return upstream_failure(&state, upstream).await;
    }
    let mut out = HeaderMap::new();
    for h in [
        header::CONTENT_TYPE,
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(v) = upstream.headers().get(&h) {
            out.insert(h, v.clone());
        }
    }
    out.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    out.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("Content-Length, Content-Range, Accept-Ranges"),
    );
    let expected_len = upstream.content_length();
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let release_for_stream = RELEASE.with(|r| r.clone());
        let state_for_stream = state.clone();
        let server_for_stream = server.clone();
        let token_for_stream = token.clone();
        let raw_stream = upstream.bytes_stream();
        let monitored = futures_util::stream::unfold(
            (raw_stream, 0u64, false),
            move |(mut stream, mut sent, done)| {
                let state = state_for_stream.clone();
                let release = release_for_stream.clone();
                let server = server_for_stream.clone();
                let token = token_for_stream.clone();
                async move {
                    if done {
                        return None;
                    }
                    use futures_util::StreamExt;
                    match stream.next().await {
                        Some(Ok(chunk)) => {
                            sent = sent.saturating_add(chunk.len() as u64);
                            Some((
                                Ok::<bytes::Bytes, std::io::Error>(chunk),
                                (stream, sent, false),
                            ))
                        }
                        Some(Err(e)) => {
                            let detail = e.to_string();
                            record_midstream_failure(&state, &release, &detail).await;
                            sessions()
                                .lock()
                                .await
                                .remove(&format!("{}|{}", server, token));
                            Some((Err(std::io::Error::other(detail)), (stream, sent, true)))
                        }
                        None => {
                            if let Some(exp) = expected_len {
                                if sent < exp {
                                    let detail =
                                        format!("upstream ended early ({} of {} bytes)", sent, exp);
                                    record_midstream_failure(&state, &release, &detail).await;
                                    sessions()
                                        .lock()
                                        .await
                                        .remove(&format!("{}|{}", server, token));
                                }
                            }
                            None
                        }
                    }
                }
            },
        );
        Body::from_stream(monitored)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    *resp.headers_mut() = out;
    resp
}
