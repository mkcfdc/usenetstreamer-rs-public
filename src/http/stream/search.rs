//! Look up cached or fresh search results for a requested movie or episode.

use crate::cache::{keys, PARTIAL_SEARCH_TTL_SEC, SEARCH_TTL_SEC};
use crate::indexer::{search_indexers_with_outcome, SearchOptions, SearchResult};
use crate::metadata::get_media_metadata;
use crate::AppState;
use std::sync::Arc;

pub(super) async fn find_releases(
    state: &Arc<AppState>,
    media_type: &str,
    req_info: &crate::release::RequestedEpisode,
) -> Option<(Vec<SearchResult>, String, String)> {
    let metadata_start = std::time::Instant::now();
    let metadata = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        get_media_metadata(
            &state.http,
            &state.cfg,
            &state.cache,
            media_type,
            &req_info.id,
        ),
    )
    .await
    .unwrap_or_else(|_| Err("metadata deadline exceeded".into()));
    crate::http::trace::metadata(metadata_start.elapsed().as_millis() as u64);
    let meta = match metadata {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("Metadata lookup failed: {}", e);
            return None;
        }
    };

    let redis_url = state.cfg.redis_url();
    let search_key = keys::search(&req_info.id, req_info.season, req_info.episode);
    let results: Vec<SearchResult> = if let Some((cached, source)) = state
        .cache
        .get_shared_search::<Vec<SearchResult>>(&redis_url, &search_key)
        .await
    {
        crate::http::trace::cache(source);
        cached
    } else {
        state
            .cache
            .single_flight(&search_key, || async {
                if let Some((cached, source)) = state
                    .cache
                    .get_shared_search::<Vec<SearchResult>>(&redis_url, &search_key)
                    .await
                {
                    crate::http::trace::cache(source);
                    return cached;
                }
                crate::http::trace::cache("miss");
                let is_tmdb = req_info.id.starts_with("tmdb:");
                let opts = SearchOptions {
                    imdb_id: if is_tmdb {
                        meta.imdb_id.clone()
                    } else {
                        Some(req_info.id.clone())
                    },
                    tvdb_id: meta.tvdb_id.clone(),
                    tmdb_id: meta
                        .tmdb_id
                        .clone()
                        .or_else(|| req_info.id.strip_prefix("tmdb:").map(str::to_string)),
                    name: Some(meta.name.clone()),
                    year: if meta.year.is_empty() {
                        None
                    } else {
                        Some(meta.year.clone())
                    },
                    media_type: media_type.to_string(),
                    limit: 50,
                    season: req_info.season,
                    episode: req_info.episode,
                };
                let (found, outcome) =
                    search_indexers_with_outcome(&state.http, &state.cfg, &state.db, &opts).await;
                if outcome.all_succeeded {
                    state
                        .cache
                        .set_json(&redis_url, &search_key, &found, SEARCH_TTL_SEC)
                        .await;
                } else if outcome.cacheable_partial && !found.is_empty() {
                    tracing::info!(
                        results = found.len(),
                        ttl_sec = PARTIAL_SEARCH_TTL_SEC,
                        "[Search] Partial indexer search succeeded; caching combined results with shorter TTL"
                    );
                    state
                        .cache
                        .set_json(&redis_url, &search_key, &found, PARTIAL_SEARCH_TTL_SEC)
                        .await;
                } else {
                    tracing::warn!(
                        "[Search] Incomplete indexer search with no usable results; not cached"
                    );
                }
                found
            })
            .await
    };

    if results.is_empty() {
        return None;
    }

    Some((results, redis_url, search_key))
}
