//! Streaming-server settings, shared media client, and playback sessions.

use crate::cache::generate_opaque_token;
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, Method},
};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

pub const DEFAULT_SERVER_URL: &str = "http://127.0.0.1:11470";

#[derive(Clone)]
pub(super) struct Session {
    pub(super) key: String,
    pub(super) created: Instant,
}

pub(super) fn sessions() -> &'static tokio::sync::Mutex<HashMap<String, Session>> {
    static S: OnceLock<tokio::sync::Mutex<HashMap<String, Session>>> = OnceLock::new();
    S.get_or_init(|| tokio::sync::Mutex::new(HashMap::new()))
}

pub(super) fn media_client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .expect("media client")
    })
}

pub(super) fn setting(state: &AppState, key: &str, default: &str) -> String {
    state
        .db
        .get_or_set_setting(key, default, "Streaming server playback configuration")
        .trim()
        .trim_end_matches('/')
        .to_string()
}

pub(super) fn valid_base(s: &str) -> bool {
    url::Url::parse(s).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https")
            && u.host_str().is_some()
            && u.username().is_empty()
            && u.password().is_none()
    })
}

pub(super) fn stream_url(base: &str, key: &str) -> String {
    format!("{}/nzb/stream?key={}", base, key)
}

pub(super) async fn create_session(
    state: Arc<AppState>,
    token: &str,
    server: &str,
) -> Result<String, ()> {
    let nzb = crate::http::nzb_proxy::nzb_token_proxy_handler(
        State(state.clone()),
        Path(token.to_string()),
    )
    .await;
    if !nzb.status().is_success() {
        tracing::warn!(status = nzb.status().as_u16(), "Playback: NZB fetch failed");
        return Err(());
    }
    let body = axum::body::to_bytes(nzb.into_body(), 32 * 1024 * 1024)
        .await
        .map_err(|_| ())?;
    let key = generate_opaque_token();
    let resp = media_client()
        .post(format!("{}/nzb/create/{}", server, key))
        .header(header::CONTENT_TYPE, "application/x-nzb")
        .body(body)
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| {
            tracing::warn!(
                "Playback: streaming server unavailable: {}",
                e.without_url()
            );
        })?;
    if !resp.status().is_success() {
        tracing::warn!(
            status = resp.status().as_u16(),
            "Playback: streaming server rejected NZB"
        );
        return Err(());
    }
    let v: serde_json::Value = resp.json().await.map_err(|_| ())?;
    if v.get("key").and_then(|k| k.as_str()) != Some(key.as_str())
        || !v
            .get("files")
            .and_then(|f| f.as_array())
            .is_some_and(|f| !f.is_empty())
    {
        return Err(());
    }
    let mut map = sessions().lock().await;
    map.retain(|_, s| s.created.elapsed() < Duration::from_secs(6 * 3600));
    if map.len() >= 256 {
        if let Some(oldest) = map
            .iter()
            .min_by_key(|(_, s)| s.created)
            .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
    }
    map.insert(
        format!("{}|{}", server, token),
        Session {
            key: key.clone(),
            created: Instant::now(),
        },
    );
    tracing::info!("Playback: created streaming server session");
    Ok(key)
}

pub(super) async fn existing(server: &str, token: &str) -> Option<String> {
    sessions()
        .lock()
        .await
        .get(&format!("{}|{}", server, token))
        .map(|s| s.key.clone())
}

pub(super) async fn ensure_session(
    state: Arc<AppState>,
    token: &str,
    server: &str,
) -> Result<String, ()> {
    let lock_key = format!("play:{}|{}", server, token);
    let state2 = state.clone();
    state
        .cache
        .single_flight(&lock_key, || async move {
            if let Some(key) = existing(server, token).await {
                let check = media_client()
                    .head(stream_url(server, &key))
                    .timeout(Duration::from_secs(30))
                    .send()
                    .await;
                match check {
                    Ok(r) if r.status() != reqwest::StatusCode::NOT_FOUND => {
                        if r.status().is_success() {
                            return Ok(key);
                        }
                        return Err(());
                    }
                    Ok(_) => {}
                    Err(_) => return Err(()),
                }
            }
            create_session(state2, token, server).await
        })
        .await
}

pub(super) async fn proxy_request(
    method: &Method,
    headers: &HeaderMap,
    server: &str,
    key: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    let mut req = media_client().request(method.clone(), stream_url(server, key));
    for h in [header::RANGE, header::IF_RANGE] {
        if let Some(v) = headers.get(&h) {
            req = req.header(h, v);
        }
    }
    req.send().await
}
