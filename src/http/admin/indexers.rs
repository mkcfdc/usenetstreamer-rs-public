//! Manage and test indexer configuration.

use crate::config::mask_secret;
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

pub async fn list_indexers(State(state): State<Arc<AppState>>) -> Response {
    let rows: Vec<Value> = state
        .db
        .get_all_indexers()
        .into_iter()
        .map(|i| {
            json!({
                "id": i.id,
                "name": i.name,
                "url": i.url,
                "api_key": mask_secret(&i.api_key),
                "has_api_key": !i.api_key.is_empty(),
                "enabled": i.enabled
            })
        })
        .collect();
    Json(rows).into_response()
}

#[derive(Deserialize)]
pub struct CreateIndexerReq {
    pub name: String,
    pub url: String,
    pub api_key: String,
}

pub async fn create_indexer(
    State(state): State<Arc<AppState>>,
    Json(req): Json<CreateIndexerReq>,
) -> Response {
    if req.name.trim().is_empty() || req.url.trim().is_empty() || req.api_key.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "Name, URL, and API Key are required." })),
        )
            .into_response();
    }
    match state.db.add_indexer(&req.name, &req.url, &req.api_key) {
        Ok(id) => (
            StatusCode::CREATED,
            Json(json!({ "id": id, "message": "Indexer added successfully." })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": e })),
        )
            .into_response(),
    }
}

pub async fn delete_indexer(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    match state.db.remove_indexer(id) {
        Ok(_) => Json(json!({ "message": "Indexer removed." })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": e })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct ToggleReq {
    pub enabled: Option<bool>,
    pub active: Option<bool>,
}

pub async fn toggle_indexer(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(req): Json<ToggleReq>,
) -> Response {
    let enabled = req.enabled.or(req.active).unwrap_or(true);
    match state.db.toggle_indexer(id, enabled) {
        Ok(_) => Json(json!({ "message": "Indexer updated." })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": e })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
pub struct TestIndexerReq {
    pub url: String,
    pub api_key: String,
}

pub async fn test_indexer(
    State(state): State<Arc<AppState>>,
    Json(req): Json<TestIndexerReq>,
) -> Response {
    if req.url.trim().is_empty() || req.api_key.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "message": "URL and API Key are required." })),
        )
            .into_response();
    }
    let url = format!("{}/api", req.url.trim().trim_end_matches('/'));
    let resp = state
        .http
        .get(&url)
        .query(&[("t", "caps"), ("apikey", req.api_key.trim())])
        .timeout(Duration::from_secs(10))
        .send()
        .await;
    match resp {
        Ok(r) if r.status().is_success() => {
            let headers = r.headers().clone();
            let txt = r.text().await.unwrap_or_default();
            for i in state.db.get_all_indexers() {
                if i.url.trim_end_matches('/') == req.url.trim().trim_end_matches('/') {
                    let key = crate::db::BudgetKey::indexer(&i);
                    state
                        .db
                        .record_indexer_limits(&key, crate::db::parse_limits(&headers, Some(&txt)));
                }
            }
            if txt.contains("<caps>") || txt.contains("<categories>") {
                Json(json!({ "success": true, "message": "Connection Successful!" }))
                    .into_response()
            } else {
                Json(json!({ "success": false, "message": "Unexpected response from indexer." }))
                    .into_response()
            }
        }
        Ok(r) if r.status() == StatusCode::UNAUTHORIZED || r.status() == StatusCode::FORBIDDEN => {
            Json(json!({ "success": false, "message": "Auth Failed: Invalid API Key." }))
                .into_response()
        }
        Ok(r) => Json(json!({
            "success": false,
            "message": format!("HTTP Error: {}", r.status().as_u16())
        }))
        .into_response(),
        Err(e) => Json(json!({
            "success": false,
            "message": format!("Connection error: {}", e.without_url())
        }))
        .into_response(),
    }
}
