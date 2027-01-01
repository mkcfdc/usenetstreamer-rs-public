//! Prowlarr search provider (/api/v1/search), reading live settings dynamically.

use super::{filter_and_dedupe, SearchOptions, SearchResult};
use crate::config::Config;
use futures_util::future::join_all;
use serde_json::Value;
use std::collections::HashSet;
use std::time::Duration;

fn is_usenet_result(item: &Value) -> bool {
    let proto = item
        .get("protocol")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if proto != "usenet" {
        return false;
    }
    let guid = item
        .get("guid")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let url = item
        .get("downloadUrl")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    !(guid.starts_with("magnet:")
        || url.starts_with("magnet:")
        || guid.ends_with(".torrent")
        || url.ends_with(".torrent"))
}

pub async fn search_prowlarr(
    http: &reqwest::Client,
    cfg: &Config,
    opts: &SearchOptions,
) -> Vec<SearchResult> {
    let base_url = cfg.prowlarr_url();
    let api_key = cfg.prowlarr_api_key();
    if base_url.is_empty() || api_key.is_empty() {
        return super::status::failed();
    }

    let mut plans: Vec<(&str, String)> = Vec::new();
    let mut seen = HashSet::new();
    let mut add = |t: &'static str, q: String| {
        if !q.is_empty() && seen.insert(format!("{}|{}", t, q)) {
            plans.push((t, q));
        }
    };

    let default_t = if opts.media_type == "series" {
        "tvsearch"
    } else if opts.media_type == "movie" {
        "movie"
    } else {
        "search"
    };

    if let Some(ref imdb) = opts.imdb_id {
        add(default_t, format!("{{ImdbId:{}}}", imdb));
    }
    if opts.media_type == "series" {
        if let Some(ref tvdb) = opts.tvdb_id {
            add("tvsearch", format!("{{TvdbId:{}}}", tvdb));
        }
    }
    if opts.media_type == "movie" {
        if let Some(ref tmdb) = opts.tmdb_id {
            add("movie", format!("{{TmdbId:{}}}", tmdb));
        }
    }
    if let Some(ref name) = opts.name {
        let mut tq = name.clone();
        if opts.media_type == "movie" {
            if let Some(ref yr) = opts.year {
                if !yr.is_empty() {
                    tq.push_str(&format!(" ({})", yr));
                }
            }
        } else if opts.media_type == "series" {
            if let (Some(s), Some(e)) = (opts.season, opts.episode) {
                tq.push_str(&format!(" S{:02}E{:02}", s, e));
            }
        }
        add("search", tq);
    }

    if plans.is_empty() {
        return Vec::new();
    }

    let mut base_params: Vec<(String, String)> = vec![
        ("apikey".into(), api_key),
        ("limit".into(), opts.limit.to_string()),
        ("offset".into(), "0".into()),
        ("indexerIds".into(), "-1".into()),
        ("protocol".into(), "usenet".into()),
        (
            "categories".into(),
            if opts.media_type == "series" {
                "5000".into()
            } else {
                "2000".into()
            },
        ),
    ];
    if let Some(s) = opts.season {
        base_params.push(("season".into(), s.to_string()));
    }
    if let Some(e) = opts.episode {
        base_params.push(("ep".into(), e.to_string()));
    }

    let url = format!("{}/api/v1/search", base_url);
    let futs: Vec<_> = plans
        .into_iter()
        .map(|(t, q)| {
            let mut p = base_params.clone();
            p.push(("type".into(), t.into()));
            p.push(("query".into(), q));
            let u = url.clone();
            async move {
                let limit_key = format!("prowlarr:{}", u);
                if super::status::blocked(&limit_key) {
                    return super::status::failed();
                }
                let resp = match http
                    .get(&u)
                    .query(&p)
                    .timeout(Duration::from_secs(15))
                    .send()
                    .await
                {
                    Ok(r) if r.status().is_success() => r,
                    Ok(r) => {
                        super::status::http_failure(
                            "Prowlarr",
                            &limit_key,
                            r.status(),
                            r.headers(),
                        );
                        let headers = r.headers().clone();
                        if r.status().as_u16() != 429 {
                            if let Ok(body) = r.text().await {
                                if super::status::is_limit_text(&body) {
                                    super::status::rate_limited(Some(&headers), &limit_key);
                                }
                            }
                        }
                        return Vec::new();
                    }
                    Err(e) => {
                        tracing::warn!("[Prowlarr] request failed: {}", e.without_url());
                        return super::status::failed();
                    }
                };
                let headers = resp.headers().clone();
                let arr: Vec<Value> = match resp.text().await {
                    Ok(body) => match serde_json::from_str::<Vec<Value>>(&body) {
                        Ok(v) => {
                            super::status::clear(&limit_key);
                            v
                        }
                        Err(_) => {
                            if super::status::is_limit_text(&body) {
                                super::status::rate_limited(Some(&headers), &limit_key);
                            }
                            return super::status::failed();
                        }
                    },
                    Err(_) => return super::status::failed(),
                };
                arr.into_iter()
                    .filter(is_usenet_result)
                    .filter_map(|item| {
                        let title = item.get("title")?.as_str()?.to_string();
                        let dl = item.get("downloadUrl")?.as_str()?.to_string();
                        Some(SearchResult {
                            guid: item
                                .get("guid")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            title: title.clone(),
                            download_url: dl,
                            size: item.get("size").and_then(|v| v.as_u64()).unwrap_or(0),
                            file_name: item
                                .get("fileName")
                                .and_then(|v| v.as_str())
                                .map(str::to_string)
                                .or(Some(title)),
                            indexer: item
                                .get("indexer")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            age: item.get("age").and_then(|v| v.as_i64()).unwrap_or(0),
                            grabs: item.get("grabs").and_then(|v| v.as_i64()),
                            protocol: Some("usenet".into()),
                            alternates: Vec::new(),
                        })
                    })
                    .collect()
            }
        })
        .collect();

    let flat: Vec<SearchResult> = join_all(futs).await.into_iter().flatten().collect();
    filter_and_dedupe(flat, opts, true, true)
}
