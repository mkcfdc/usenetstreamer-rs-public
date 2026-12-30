//! Axum HTTP router, CORS, static icon, manifest, stream, NZB proxy, and LAN-only Config UI.

pub mod admin;
pub mod failure_video;
pub mod nzb_proxy;
pub mod play;
pub mod stream;
pub mod trace;

use crate::AppState;
use axum::{
    extract::{Path, State},
    http::{header, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
    Json, Router,
};
use serde_json::json;
use std::sync::Arc;
use tower_http::cors::{Any, CorsLayer};

const ICON_PNG: &[u8] = include_bytes!("../../assets/icon.png");

pub fn build_router(state: Arc<AppState>) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([
            Method::GET,
            Method::HEAD,
            Method::OPTIONS,
            Method::POST,
            Method::PUT,
            Method::PATCH,
            Method::DELETE,
        ])
        .allow_headers(Any)
        .max_age(std::time::Duration::from_secs(86400));

    Router::new()
        .route("/", get(root_handler))
        .route("/health", get(health_handler))
        .route("/assets/icon.png", get(icon_handler))
        .route("/:api_key/assets/icon.png", get(icon_handler))
        .route("/:api_key/manifest.json", get(manifest_handler))
        .route(
            "/:api_key/stream/:media_type/:encoded_params",
            get(stream::stream_handler),
        )
        .route("/nzb/:token_nzb", get(nzb_proxy::nzb_token_proxy_handler))
        .route("/play/:token", get(play::play_handler))
        .route(
            "/nzb/proxy/:hash_nzb",
            get(nzb_proxy::nzb_hash_proxy_handler),
        )
        .route(
            "/assets/failure_video.mp4",
            get(failure_video::failure_video_handler).head(failure_video::failure_video_handler),
        )
        .route(
            "/:api_key/nzb/stream/:hash",
            get(failure_video::failure_video_handler).head(failure_video::failure_video_handler),
        )
        // LAN-only Config UI & Admin API (credentials always masked in responses)
        .route("/configure", get(admin::configure_page))
        .route("/api/config", get(admin::get_config).put(admin::put_config))
        .route(
            "/api/indexers",
            get(admin::list_indexers).post(admin::create_indexer),
        )
        .route("/api/indexers/:id", delete(admin::delete_indexer))
        .route("/api/indexers/:id/toggle", patch(admin::toggle_indexer))
        .route("/api/test_indexer", post(admin::test_indexer))
        .route("/api/nntp", get(admin::list_nntp).post(admin::create_nntp))
        .route("/api/nntp/:id", delete(admin::delete_nntp))
        .route("/api/nntp/:id/toggle", patch(admin::toggle_nntp))
        .route("/api/health", get(admin::api_health))
        .layer(axum::middleware::from_fn(trace::middleware))
        .layer(cors)
        .layer(axum::middleware::from_fn(configure_cors))
        .with_state(state)
}

// The configure page contains personal install links; never let other sites read it.
async fn configure_cors(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let is_configure = req.uri().path() == "/configure";
    let mut resp = next.run(req).await;
    if is_configure {
        resp.headers_mut()
            .remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
        resp.headers_mut()
            .remove(header::ACCESS_CONTROL_ALLOW_HEADERS);
        resp.headers_mut()
            .remove(header::ACCESS_CONTROL_ALLOW_METHODS);
    }
    resp
}

async fn root_handler() -> impl IntoResponse {
    (
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        "Hello, the server is running! This is usenetstreamer-rs (Rust port of UsenetStreamer).",
    )
}

async fn health_handler() -> impl IntoResponse {
    Json(json!({ "status": "ok" }))
}

async fn icon_handler() -> Response {
    (
        [
            (header::CONTENT_TYPE, HeaderValue::from_static("image/png")),
            (
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=86400, immutable"),
            ),
        ],
        ICON_PNG,
    )
        .into_response()
}

pub fn check_maintenance(state: &AppState) -> Option<Response> {
    let missing = state.cfg.validate();
    if !missing.is_empty() {
        let body = format!(
            "[System Maintenance] Configuration required.\nMissing: {}\nOpen /configure or use the manage CLI.",
            missing.join(", ")
        );
        return Some((StatusCode::SERVICE_UNAVAILABLE, body).into_response());
    }
    None
}

pub(crate) struct ExternalOrigin {
    pub scheme: &'static str,
    pub host: String,
    pub forwarded_https: bool,
}

impl ExternalOrigin {
    pub fn base(&self) -> String {
        format!("{}://{}", self.scheme, self.host)
    }
}

/// Determine the external origin. Forwarded headers are accepted only from LAN peers.
pub(crate) fn external_origin(
    ext: &axum::http::Extensions,
    uri: &axum::http::Uri,
    headers: &axum::http::HeaderMap,
) -> Option<ExternalOrigin> {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()))?;
    if !admin::valid_host(host) {
        return None;
    }
    let direct_tls = ext.get::<crate::tls::SecureTransport>().is_some();
    let trusted_proxy = ext
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .is_some_and(|c| admin::is_lan_ip(c.0.ip()));
    let forwarded_https = !direct_tls
        && trusted_proxy
        && headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.rsplit(',').next())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("https"));
    let secure = direct_tls || forwarded_https;
    let host = if secure {
        host.strip_suffix(":443").unwrap_or(host)
    } else {
        host
    };
    Some(ExternalOrigin {
        scheme: if secure { "https" } else { "http" },
        host: host.to_string(),
        forwarded_https,
    })
}

async fn manifest_handler(
    State(state): State<Arc<AppState>>,
    Path(api_key): Path<String>,
    ext: axum::http::Extensions,
    uri: axum::http::Uri,
    headers: axum::http::HeaderMap,
) -> Response {
    if let Some(resp) = check_maintenance(&state) {
        return resp;
    }
    if api_key != state.cfg.addon_shared_secret() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Unauthorized" })),
        )
            .into_response();
    }
    let base = external_origin(&ext, &uri, &headers)
        .map(|o| o.base())
        .unwrap_or_else(|| state.cfg.addon_base_url());
    let addon_id = state
        .cfg
        .addon_manifest_setting("ADDON_ID", "com.usenet.streamer");
    let addon_name = state
        .cfg
        .addon_manifest_setting("ADDON_NAME", "UsenetStreamer");
    let desc = if state.cfg.official_server_compat() {
        "Usenet-powered instant streams for Stremio (Official Server Compatibility Mode)"
    } else {
        "Usenet-powered instant streams for Stremio (Private Mode via stremio-server-rs)"
    };
    Json(json!({
        "id": addon_id,
        "version": "1.0.1",
        "name": addon_name,
        "description": desc,
        "logo": format!("{}/assets/icon.png", base),
        "resources": ["stream"],
        "types": ["movie", "series"],
        "catalogs": [],
        "idPrefixes": ["tt", "tmdb:"]
    }))
    .into_response()
}
