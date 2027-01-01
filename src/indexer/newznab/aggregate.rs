//! Query enabled Newznab indexers in parallel and combine their results.

use crate::db::Db;
use crate::indexer::{filter_and_dedupe, SearchOptions, SearchResult};
use chrono::Utc;
use std::time::Duration;

use super::*;

pub async fn search_direct(
    http: &reqwest::Client,
    db: &Db,
    opts: &SearchOptions,
) -> Vec<SearchResult> {
    let indexers = db.get_enabled_indexers();
    if indexers.is_empty() {
        tracing::warn!("[Search] No enabled Newznab indexers configured");
        crate::indexer::status::mark_failed();
        return Vec::new();
    }

    let mut base_params: Vec<(String, String)> = vec![
        ("limit".into(), opts.limit.to_string()),
        ("extended".into(), "1".into()),
        ("o".into(), "json".into()),
    ];
    if opts.media_type == "series" {
        base_params.push(("cat".into(), TV_CATEGORIES.into()));
    } else if opts.media_type == "movie" {
        base_params.push(("cat".into(), MOVIE_CATEGORIES.into()));
    }

    let mode = if opts.media_type == "movie" && opts.imdb_id.is_some() {
        let imdb = opts
            .imdb_id
            .as_deref()
            .unwrap_or("")
            .trim_start_matches("tt");
        base_params.push(("imdbid".into(), imdb.into()));
        "movie"
    } else if opts.media_type == "series" && opts.tvdb_id.is_some() {
        base_params.push(("tvdbid".into(), opts.tvdb_id.clone().unwrap_or_default()));
        if let Some(s) = opts.season {
            if s > 0 {
                base_params.push(("season".into(), s.to_string()));
            }
        }
        if let Some(e) = opts.episode {
            if e > 0 {
                base_params.push(("ep".into(), e.to_string()));
            }
        }
        "tvsearch"
    } else if let Some(ref name) = opts.name {
        let mut q = name.clone();
        if opts.media_type == "movie" {
            if let Some(ref yr) = opts.year {
                if !yr.is_empty() {
                    q.push(' ');
                    q.push_str(yr);
                }
            }
        } else if let (Some(s), Some(e)) = (opts.season, opts.episode) {
            q.push_str(&format!(" S{:02}E{:02}", s, e));
        }
        base_params.push(("q".into(), q));
        if opts.media_type == "series" {
            "tvsearch"
        } else if opts.media_type == "movie" {
            "movie"
        } else {
            "search"
        }
    } else {
        "search"
    };
    base_params.push(("t".into(), mode.into()));

    let now = Utc::now();
    use crate::http::trace;
    use futures_util::StreamExt;

    let started = tokio::time::Instant::now();
    let budget = trace::remaining(6500).min(Duration::from_secs(6));
    let hard = started + budget;
    let soft = started + budget.min(Duration::from_millis(4000));
    type IndexerSlot = (String, Vec<SearchResult>, bool, bool);
    let mut slots: Vec<Option<IndexerSlot>> = (0..indexers.len()).map(|_| None).collect();

    let keys: Vec<String> = indexers
        .iter()
        .map(|idx| {
            crate::cache::md5_hex(&format!(
                "{}|{}|{}|{}|{}",
                idx.id,
                idx.url,
                crate::cache::md5_hex(&idx.api_key),
                idx.name,
                serde_json::to_string(&base_params).unwrap_or_default()
            ))
        })
        .collect();
    let logs: Vec<_> = indexers
        .iter()
        .map(|idx| trace::new_indexer(&idx.name))
        .collect();

    {
        let mut pending = futures_util::stream::FuturesUnordered::new();
        for (n, idx) in indexers.iter().enumerate() {
            let key = keys[n].as_str();
            let log = logs[n].clone();
            let base_params = &base_params;
            pending.push(async move {
                let begin = std::time::Instant::now();
                let limit_key = format!("newznab:{}:{}/api", idx.id, idx.url.trim_end_matches('/'));
                let result = trace::scope_indexer(log.clone(), async {
                    if let Some(cached) = crate::indexer::status::partial_get(key) {
                        trace::indexer_status("cached");
                        (cached, true, false)
                    } else if crate::indexer::status::blocked(&limit_key) {
                        trace::indexer_status("backoff");
                        let long = crate::indexer::status::in_long_backoff(&limit_key);
                        (Vec::new(), false, long)
                    } else {
                        let result = crate::indexer::status::track(fetch_remote(
                            db,
                            http,
                            idx,
                            base_params,
                            now,
                        ))
                        .await;
                        if result.1 {
                            trace::indexer_status("ok");
                        }
                        (result.0, result.1, false)
                    }
                })
                .await;
                {
                    let mut l = log.lock().unwrap_or_else(|e| e.into_inner());
                    l.duration_ms = begin.elapsed().as_millis() as u64;
                    l.results = result.0.len();
                    trace::record(l.clone());
                }
                (n, key.to_string(), result.0, result.1, result.2)
            });
        }

        while !pending.is_empty() {
            let now_t = tokio::time::Instant::now();
            if now_t >= hard {
                break;
            }
            let useful = slots
                .iter()
                .flatten()
                .any(|(_, items, _, _)| crate::indexer::has_matching_result(items, opts));
            if now_t >= soft && useful {
                break;
            }
            let wake = if now_t < soft { soft } else { hard };
            tokio::select! {
                item = pending.next() => {
                    if let Some((n, key, items, ok, long_backoff)) = item {
                        slots[n] = Some((key, items, ok, long_backoff));
                    }
                }
                _ = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    let elapsed = started.elapsed().as_millis() as u64;
    let grouped: Vec<_> = slots
        .into_iter()
        .enumerate()
        .map(|(n, slot)| {
            slot.unwrap_or_else(|| {
                let mut l = logs[n].lock().unwrap_or_else(|e| e.into_inner());
                l.status = "deadline".into();
                l.duration_ms = elapsed;
                trace::record(l.clone());
                (keys[n].clone(), Vec::new(), false, false)
            })
        })
        .collect();
    let complete = grouped.iter().all(|(_, _, ok, _)| *ok);
    let any_ok = grouped.iter().any(|(_, _, ok, _)| *ok);
    let only_long_backoff_failed =
        any_ok && grouped.iter().all(|(_, _, ok, long_bo)| *ok || *long_bo);
    if any_ok {
        crate::indexer::status::mark_succeeded();
    }
    if only_long_backoff_failed {
        crate::indexer::status::mark_cacheable_partial();
    }
    if complete {
        for (key, _, _, _) in &grouped {
            crate::indexer::status::partial_remove(key);
        }
    } else {
        crate::indexer::status::mark_failed();
        for (key, items, ok, _) in &grouped {
            if *ok {
                crate::indexer::status::partial_put(key, items);
            }
        }
    }
    let grouped: Vec<_> = grouped.into_iter().map(|(_, items, _, _)| items).collect();
    let flat: Vec<SearchResult> = grouped.into_iter().flatten().collect();
    filter_and_dedupe(flat, opts, false, false)
}
