//! Request-scoped tracing. Never record the raw request path, which contains the add-on secret.

use axum::{
    extract::{MatchedPath, Request},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use serde::Serialize;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

pub const REQUEST_LIMIT: Duration = Duration::from_millis(7800);

#[derive(Clone, Serialize)]
pub struct IndexerLog {
    pub indexer: String,
    pub status: String,
    pub http_status: Option<u16>,
    pub duration_ms: u64,
    pub results: usize,
}

pub struct Trace {
    pub start: Instant,
    data: Mutex<TraceData>,
}

#[derive(Default, Serialize)]
struct TraceData {
    cache: String,
    metadata_ms: Option<u64>,
    nzbcheck_ms: Option<u64>,
    streams: Option<usize>,
    indexers: Vec<IndexerLog>,
}

tokio::task_local! {
    static REQUEST: Arc<Trace>;
    static INDEXER: Arc<Mutex<IndexerLog>>;
}

fn update(f: impl FnOnce(&mut TraceData)) {
    let _ = REQUEST.try_with(|r| f(&mut r.data.lock().unwrap_or_else(|e| e.into_inner())));
}

pub fn cache(s: &str) {
    update(|d| d.cache = s.to_string());
}
pub fn metadata(ms: u64) {
    update(|d| d.metadata_ms = Some(ms));
}
pub fn nzbcheck(ms: u64) {
    update(|d| d.nzbcheck_ms = Some(ms));
}
pub fn streams(n: usize) {
    update(|d| d.streams = Some(n));
}

pub fn remaining(limit_ms: u64) -> Duration {
    REQUEST
        .try_with(|r| {
            (r.start + Duration::from_millis(limit_ms)).saturating_duration_since(Instant::now())
        })
        .unwrap_or_else(|_| Duration::from_millis(limit_ms))
}

pub fn new_indexer(name: &str) -> Arc<Mutex<IndexerLog>> {
    Arc::new(Mutex::new(IndexerLog {
        indexer: name.to_string(),
        status: "pending".into(),
        http_status: None,
        duration_ms: 0,
        results: 0,
    }))
}

pub fn indexer_status(status: &str) {
    let _ = INDEXER.try_with(|i| {
        i.lock().unwrap_or_else(|e| e.into_inner()).status = status.to_string();
    });
}

pub fn indexer_error() {
    let _ = INDEXER.try_with(|i| {
        let mut i = i.lock().unwrap_or_else(|e| e.into_inner());
        if i.status != "rate_limited" {
            i.status = "error".into();
        }
    });
}

pub fn indexer_http(code: u16) {
    let _ = INDEXER.try_with(|i| {
        i.lock().unwrap_or_else(|e| e.into_inner()).http_status = Some(code);
    });
}

pub async fn scope_indexer<F: std::future::Future>(log: Arc<Mutex<IndexerLog>>, f: F) -> F::Output {
    INDEXER.scope(log, f).await
}

pub fn record(log: IndexerLog) {
    tracing::info!(
        indexer = %log.indexer,
        status = %log.status,
        http_status = ?log.http_status,
        duration_ms = log.duration_ms,
        results = log.results,
        "Indexer search"
    );
    update(|d| d.indexers.push(log));
}

struct Guard {
    route: String,
    id_hash: String,
    media_type: String,
    trace: Arc<Trace>,
    finished: bool,
}

impl Guard {
    fn emit(&mut self, outcome: &str, http_status: u16) {
        self.finished = true;
        let d = self.trace.data.lock().unwrap_or_else(|e| e.into_inner());
        let details = serde_json::to_string(&*d).unwrap_or_default();
        tracing::info!(
            route = %self.route,
            media_type = %self.media_type,
            id_hash = %self.id_hash,
            http_status,
            outcome,
            duration_ms = self.trace.start.elapsed().as_millis() as u64,
            details = %details,
            "Stream request"
        );
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.finished {
            self.emit("cancelled", 0);
        }
    }
}

pub async fn middleware(req: Request, next: Next) -> Response {
    let route = req
        .extensions()
        .get::<MatchedPath>()
        .map(|p| p.as_str().to_string());
    if route.as_deref() != Some("/:api_key/stream/:media_type/:encoded_params") {
        return next.run(req).await;
    }
    let parts: Vec<&str> = req.uri().path().split('/').collect();
    let media_type = match parts.get(3).copied() {
        Some("movie") => "movie",
        Some("series") => "series",
        _ => "unknown",
    }
    .to_string();
    let raw = parts.get(4).copied().unwrap_or("");
    let decoded = percent_encoding::percent_decode_str(raw).decode_utf8_lossy();
    let id = decoded.strip_suffix(".json").unwrap_or(&decoded);
    let id_hash = crate::cache::md5_hex(id)[..12].to_string();
    let trace = Arc::new(Trace {
        start: Instant::now(),
        data: Mutex::new(TraceData::default()),
    });
    let mut guard = Guard {
        route: "/:redacted/stream/:media_type/:id".into(),
        id_hash,
        media_type,
        trace: trace.clone(),
        finished: false,
    };
    match REQUEST
        .scope(trace, tokio::time::timeout(REQUEST_LIMIT, next.run(req)))
        .await
    {
        Ok(resp) => {
            guard.emit("completed", resp.status().as_u16());
            resp
        }
        Err(_) => {
            guard.emit("deadline", StatusCode::OK.as_u16());
            Json(serde_json::json!({ "streams": [] })).into_response()
        }
    }
}
