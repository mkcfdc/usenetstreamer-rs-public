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
        if !crate::http::play::is_permanent_mark(&message) {
            let hash = crate::cache::md5_hex(&release);
            let indexer = state
                .cache
                .get_json::<crate::http::stream::StoredStreamMeta>(&redis_url, &keys::stream(&hash))
                .await
                .map(|m| m.indexer);
            crate::availability::schedule_rechecks(
                state.0.clone(),
                redis_url.clone(),
                vec![crate::availability::CheckTarget {
                    hash,
                    download_url: release,
                    indexer,
                }],
            );
        }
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
        let release = RELEASE.with(|r| r.clone());
        record_played(&state, &release).await;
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
    let body = if method == Method::HEAD || status == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
        if method == Method::HEAD {
            Body::empty()
        } else {
            Body::from_stream(upstream.bytes_stream())
        }
    } else {
        let context = Monitor {
            state: state.clone(),
            release: RELEASE.with(|r| r.clone()),
            session: format!("{}|{}", server, token),
        };
        Body::from_stream(monitor_upstream(
            upstream.bytes_stream(),
            expected_len,
            std::sync::Arc::new(context),
        ))
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = status;
    *resp.headers_mut() = out;
    resp
}

struct Monitor {
    state: Arc<AppState>,
    release: String,
    session: String,
}

/// Relay upstream media. A failure is recorded only when the upstream itself returns
/// an error or ends before its declared length. If the client disconnects or seeks,
/// this stream is dropped and nothing is recorded.
fn monitor_upstream<S, E>(
    stream: S,
    expected_len: Option<u64>,
    monitor: Arc<Monitor>,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, std::io::Error>>
where
    S: futures_util::Stream<Item = Result<bytes::Bytes, E>> + Unpin,
    E: std::fmt::Display,
{
    futures_util::stream::unfold(
        (stream, 0u64, false, monitor),
        move |(mut stream, mut sent, done, monitor)| async move {
            if done {
                return None;
            }
            use futures_util::StreamExt;
            match stream.next().await {
                Some(Ok(chunk)) => {
                    if sent == 0 && !chunk.is_empty() {
                        record_played(&monitor.state, &monitor.release).await;
                    }
                    sent = sent.saturating_add(chunk.len() as u64);
                    Some((Ok(chunk), (stream, sent, false, monitor)))
                }
                Some(Err(e)) => {
                    let detail = e.to_string();
                    note_failure(&monitor, &detail).await;
                    Some((
                        Err(std::io::Error::other(detail)),
                        (stream, sent, true, monitor),
                    ))
                }
                None => {
                    if let Some(exp) = expected_len {
                        if sent < exp {
                            let detail =
                                format!("upstream ended early ({} of {} bytes)", sent, exp);
                            note_failure(&monitor, &detail).await;
                            return Some((
                                Err(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    detail,
                                )),
                                (stream, sent, true, monitor),
                            ));
                        }
                    }
                    None
                }
            }
        },
    )
}

async fn note_failure(monitor: &Monitor, detail: &str) {
    record_midstream_failure(&monitor.state, &monitor.release, detail).await;
    sessions().lock().await.remove(&monitor.session);
}
