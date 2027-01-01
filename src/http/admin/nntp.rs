//! Manage NNTP servers and report administration health.

use crate::config::mask_secret;
use crate::db::NewNntpServer;
use crate::AppState;
use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::sync::Arc;

use super::*;

pub async fn list_nntp(State(state): State<Arc<AppState>>) -> Response {
    let rows: Vec<Value> = state
        .db
        .get_all_nntp_servers()
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id,
                "name": s.name,
                "host": s.host,
                "port": s.port,
                "username": mask_secret(s.username.as_deref().unwrap_or("")),
                "password": mask_secret(s.password.as_deref().unwrap_or("")),
                "has_credentials": s.username.as_deref().map(|u| !u.is_empty()).unwrap_or(false),
                "ssl": s.ssl,
                "connection_count": s.connection_count,
                "priority": s.priority,
                "active": s.active
            })
        })
        .collect();
    Json(rows).into_response()
}

pub async fn create_nntp(
    State(state): State<Arc<AppState>>,
    Json(req): Json<NewNntpServer>,
) -> Response {
    if req.name.trim().is_empty() || req.host.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "message": "Name and Host are required." })),
        )
            .into_response();
    }
    match state.db.add_nntp_server(&req) {
        Ok(id) => (
            StatusCode::CREATED,
            Json(json!({ "id": id, "message": "NNTP server added." })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": e })),
        )
            .into_response(),
    }
}

pub async fn delete_nntp(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    match state.db.remove_nntp_server(id) {
        Ok(_) => Json(json!({ "message": "NNTP server removed." })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": e })),
        )
            .into_response(),
    }
}

pub async fn toggle_nntp(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(req): Json<ToggleReq>,
) -> Response {
    let active = req.active.or(req.enabled).unwrap_or(true);
    match state.db.toggle_nntp_server(id, active) {
        Ok(_) => Json(json!({ "message": "NNTP server updated." })).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "message": e })),
        )
            .into_response(),
    }
}

pub async fn api_health(State(state): State<Arc<AppState>>) -> Response {
    let redis_ok = state.cache.ping(&state.cfg.redis_url()).await;
    let enabled_indexers = state.db.get_enabled_indexers().len();
    let missing = state.cfg.validate();
    Json(json!({
        "healthy": missing.is_empty(),
        "missing": missing,
        "redis": redis_ok,
        "backgroundNzbBudget": state.db.indexer_budget_status(),
        "enabledIndexers": enabled_indexers,
        "mode": if state.cfg.official_server_compat() { "official_compat" } else { "private" }
    }))
    .into_response()
}
