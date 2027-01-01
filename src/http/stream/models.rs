//! Stremio stream responses and shared stored stream metadata.

use crate::indexer::SearchResult;
use serde::{Deserialize, Serialize};

pub(super) const GIGABYTE: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Serialize)]
pub(super) struct StreamBehaviorHints {
    #[serde(rename = "bingeGroup")]
    pub(super) binge_group: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) filename: Option<String>,
    #[serde(rename = "notWebReady")]
    pub(super) not_web_ready: bool,
    #[serde(rename = "videoSize", skip_serializing_if = "Option::is_none")]
    pub(super) video_size: Option<u64>,
}

// Serialize directly while preserving the alphabetical field order of the original responses.
#[derive(Serialize)]
pub(super) struct StremioStream {
    #[serde(rename = "behaviorHints")]
    pub(super) behavior_hints: StreamBehaviorHints,
    pub(super) description: String,
    pub(super) name: String,
    #[serde(rename = "nzbUrl", skip_serializing_if = "Option::is_none")]
    pub(super) nzb_url: Option<String>,
    /// Omitted in default Private Mode (so no NNTP credentials ever appear in stream responses).
    /// Populated ONLY when opt-in OFFICIAL_SERVER_COMPAT=true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) servers: Option<Vec<String>>,
    pub(super) size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) url: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct StoredStreamMeta {
    #[serde(rename = "downloadUrl")]
    pub download_url: String,
    pub title: String,
    pub size: u64,
    pub guid: String,
    pub indexer: String,
    #[serde(rename = "type")]
    pub media_type: String,
    #[serde(rename = "fileName")]
    pub file_name: String,
    #[serde(rename = "rawImdbId")]
    pub raw_imdb_id: String,
    // Deno's shared Redis records do not include this field.
    #[serde(rename = "searchKey", default)]
    pub search_key: String,
}

pub(super) struct RankedCandidate {
    pub(super) result: SearchResult,
    pub(super) parsed: crate::release::ParsedRelease,
    pub(super) extracted_guid: String,
    pub(super) is_complete: Option<bool>,
    pub(super) bad_label: Option<&'static str>,
    pub(super) avail: Option<String>,
    pub(super) ready: bool,
    pub(super) score: i32,
}

#[derive(Serialize)]
pub(super) struct StreamResponse {
    pub(super) streams: Vec<StremioStream>,
}

/// Only the legacy readiness field is needed when building a stream list.
pub(super) struct ReadyView(pub(super) bool);

impl<'de> Deserialize<'de> for ReadyView {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let v = serde_json::Value::deserialize(deserializer)?;
        Ok(Self(
            v.get("viewPath")
                .and_then(|p| p.as_str())
                .is_some_and(|s| !s.is_empty()),
        ))
    }
}
