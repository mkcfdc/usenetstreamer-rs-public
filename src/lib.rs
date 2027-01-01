//! usenetstreamer-rs: Rust port of UsenetStreamer for Stremio.

pub mod availability;
pub mod cache;
pub mod cli;
pub mod config;
pub mod db;
pub mod http;
pub mod indexer;
pub mod metadata;
pub mod nzbcheck;
pub mod release;
pub mod tls;

use crate::cache::Cache;
use crate::config::Config;
use crate::db::Db;
use std::sync::Arc;
use std::time::Duration;

pub struct AppState {
    pub db: Arc<Db>,
    pub cfg: Arc<Config>,
    pub cache: Arc<Cache>,
    pub http: reqwest::Client,
    pub http_no_redirect: reqwest::Client,
    pub tls: Arc<tls::TlsState>,
}

impl AppState {
    pub fn new(db: Arc<Db>) -> Self {
        let cfg = Arc::new(Config::new(db.clone()));
        let cache = Cache::new();
        let http = reqwest::Client::builder()
            .user_agent("UsenetStreamer-RS/1.0")
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest client");
        let http_no_redirect = reqwest::Client::builder()
            .user_agent("UsenetStreamer-RS/1.0")
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .expect("reqwest no-redirect client");
        Self {
            db,
            cfg,
            cache,
            http,
            http_no_redirect,
            tls: Arc::new(tls::TlsState::default()),
        }
    }
}
