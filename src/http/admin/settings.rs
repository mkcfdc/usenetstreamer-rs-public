//! Read and update add-on configuration.

use crate::config::{is_masked_or_unchanged, mask_secret};
use crate::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;

use super::*;

pub async fn get_config(State(state): State<Arc<AppState>>) -> Response {
    let mut locked = Vec::new();
    for (k, _) in CONFIG_KEYS {
        if std::env::var(k).is_ok() {
            locked.push(*k);
        }
    }
    let body = json!({
        "ADDON_BASE_URL": state.cfg.addon_base_url(),
        "ADDON_SHARED_SECRET": mask_secret(&state.cfg.addon_shared_secret()),
        "REDIS_URL": state.cfg.redis_url(),
        "INDEXING_METHOD": state.cfg.indexing_method(),
        "PROWLARR_URL": state.cfg.prowlarr_url(),
        "PROWLARR_API_KEY": mask_secret(&state.cfg.prowlarr_api_key()),
        "NZBHYDRA_URL": state.cfg.nzbhydra_url(),
        "NZBHYDRA_API_KEY": mask_secret(&state.cfg.nzbhydra_api_key()),
        "NZB_CHECK_URL": state.cfg.nzb_check_url(),
        "NZB_CHECK_API_KEY": mask_secret(&state.cfg.nzb_check_api_key()),
        "OFFICIAL_SERVER_COMPAT": state.cfg.official_server_compat(),
        "HIDE_DISC_RELEASES": state.cfg.hide_disc_releases(),
        "HTTPS_PORT": state.db.get_or_set_setting("HTTPS_PORT", "7443", "Add-on configuration"),
        "HTTPS_DISABLED": state.db.get_or_set_setting("HTTPS_DISABLED", "false", "Add-on configuration"),
        "HTTPS_TLS_CERT": state.db.get_or_set_setting("HTTPS_TLS_CERT", "", "Add-on configuration"),
        "HTTPS_TLS_KEY": state.db.get_or_set_setting("HTTPS_TLS_KEY", "", "Add-on configuration"),
        "HTTPS_TLS_HOSTNAME": state.db.get_or_set_setting("HTTPS_TLS_HOSTNAME", "", "Add-on configuration"),
        "HTTPS_IP": state.db.get_or_set_setting("HTTPS_IP", "", "Add-on configuration"),
        "ADDON_ID": state.db.get_or_set_setting("ADDON_ID", "com.usenet.streamer", "Add-on configuration"),
        "ADDON_NAME": state.db.get_or_set_setting("ADDON_NAME", "UsenetStreamer", "Add-on configuration"),
        "STREMIO_SERVER_URL": state.db.get_or_set_setting("STREMIO_SERVER_URL", crate::http::play::DEFAULT_SERVER_URL, "Streaming server playback configuration"),
        "STREMIO_SERVER_PUBLIC_URL": state.db.get_or_set_setting("STREMIO_SERVER_PUBLIC_URL", "", "Streaming server playback configuration"),
        "HDR10_SERVER_URL": state.db.get_or_set_setting("HDR10_SERVER_URL", "", "Streaming server address for HDR10 alternate streams"),
        "PLAYBACK_MODE": state.db.get_or_set_setting("PLAYBACK_MODE", "redirect", "Streaming server playback configuration"),
        "INDEXER_API_DAILY_LIMITS": state.db.get_or_set_setting("INDEXER_API_DAILY_LIMITS", "", "Optional per-indexer API search limits per rolling 24h, e.g. NZBGeek=100,NZBPlanet=50"),
        "INDEXER_API_USER_RESERVE": state.db.get_or_set_setting("INDEXER_API_USER_RESERVE", "5", "API searches per indexer kept exclusively for user requests"),
        "BACKGROUND_NZB_DAILY_LIMIT": state.db.get_or_set_setting("BACKGROUND_NZB_DAILY_LIMIT", "50", "Background NZB downloads per indexer per UTC day; 0 disables them"),
        "BACKGROUND_NZB_DAILY_LIMITS": state.db.get_or_set_setting("BACKGROUND_NZB_DAILY_LIMITS", "", "Per-indexer background limits, e.g. NZBGeek=50,NZBPlanet=20"),
        "BACKGROUND_INDEXER_LIMIT_PERCENT": state.db.get_or_set_setting("BACKGROUND_INDEXER_LIMIT_PERCENT", "80", "Stop background NZB downloads at this percentage of reported indexer limits"),
        "rankingTable": crate::release::ranking_table_json(),
        "lockedKeys": locked,
        "presets": [
            { "name": "NZBGeek", "url": "https://api.nzbgeek.info" },
            { "name": "DrunkenSlug", "url": "https://api.drunkenslug.com" },
            { "name": "NZBPlanet", "url": "https://api.nzbplanet.net" },
            { "name": "SimplyNZBs", "url": "https://simplynzbs.com" }
        ]
    });
    Json(body).into_response()
}

pub async fn put_config(
    State(state): State<Arc<AppState>>,
    Json(payload): Json<HashMap<String, Value>>,
) -> Response {
    for (k, is_secret) in CONFIG_KEYS {
        if std::env::var(k).is_ok() {
            continue;
        }
        let Some(val) = payload.get(*k) else {
            continue;
        };
        let s = match val {
            Value::String(st) => st.clone(),
            Value::Bool(b) => b.to_string(),
            _ => continue,
        };
        if *is_secret && is_masked_or_unchanged(&s) {
            continue;
        }
        if let Err(e) = state.db.update_setting(k, &s) {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "message": e })),
            )
                .into_response();
        }
    }
    Json(json!({ "message": "Configuration updated successfully" })).into_response()
}
