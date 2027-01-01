//! Indexer search providers (Direct Newznab, NZBHydra2, Prowlarr) and result filtering.

pub mod hydra;
pub mod newznab;
pub mod prowlarr;
pub mod status;

use crate::config::{Config, SearchProvider};
use crate::db::Db;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub imdb_id: Option<String>,
    pub tvdb_id: Option<String>,
    pub tmdb_id: Option<String>,
    pub name: Option<String>,
    pub year: Option<String>,
    pub media_type: String,
    pub limit: usize,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AlternateCopy {
    pub guid: Option<String>,
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
    pub size: u64,
    #[serde(rename = "fileName", default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub indexer: Option<String>,
    #[serde(default)]
    pub age: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grabs: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchResult {
    pub guid: Option<String>,
    pub title: String,
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
    pub size: u64,
    #[serde(rename = "fileName")]
    pub file_name: Option<String>,
    pub indexer: Option<String>,
    pub age: i64,
    pub grabs: Option<i64>,
    pub protocol: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alternates: Vec<AlternateCopy>,
}

/// Returns the results and whether every queried provider completed successfully.
pub async fn search_indexers(
    http: &reqwest::Client,
    cfg: &Config,
    db: &Db,
    opts: &SearchOptions,
) -> (Vec<SearchResult>, bool) {
    let (res, outcome) = search_indexers_with_outcome(http, cfg, db, opts).await;
    (res, outcome.all_succeeded)
}

/// Returns the results together with detailed completion status so callers can
/// cache partial results when healthy indexers answered while one indexer failed.
pub async fn search_indexers_with_outcome(
    http: &reqwest::Client,
    cfg: &Config,
    db: &Db,
    opts: &SearchOptions,
) -> (Vec<SearchResult>, status::SearchOutcome) {
    if matches!(cfg.search_provider(), SearchProvider::Direct) {
        return status::track_outcome(search_provider(http, cfg, db, opts)).await;
    }
    let budget = crate::http::trace::remaining(6500).min(std::time::Duration::from_secs(6));
    tokio::time::timeout(
        budget,
        status::track_outcome(search_provider(http, cfg, db, opts)),
    )
    .await
    .unwrap_or_else(|_| {
        (
            Vec::new(),
            status::SearchOutcome {
                all_succeeded: false,
                any_succeeded: false,
                cacheable_partial: false,
            },
        )
    })
}

async fn search_provider(
    http: &reqwest::Client,
    cfg: &Config,
    db: &Db,
    opts: &SearchOptions,
) -> Vec<SearchResult> {
    match cfg.search_provider() {
        SearchProvider::Prowlarr => prowlarr::search_prowlarr(http, cfg, opts).await,
        SearchProvider::Hydra => hydra::search_hydra(http, cfg, opts).await,
        SearchProvider::Direct => newznab::search_direct(http, db, opts).await,
    }
}

mod filter;

pub(crate) use filter::has_matching_result;
pub use filter::{
    dedupe_key, file_matches_episode, filter_and_dedupe, normalize_title, title_contains_name,
};
