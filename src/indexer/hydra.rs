//! NZBHydra2 search provider.

use super::{filter_and_dedupe, SearchOptions, SearchResult};
use crate::config::Config;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::time::Duration;

pub async fn search_hydra(
    http: &reqwest::Client,
    cfg: &Config,
    opts: &SearchOptions,
) -> Vec<SearchResult> {
    let base_url = cfg.nzbhydra_url();
    let api_key = cfg.nzbhydra_api_key();
    if base_url.is_empty() || api_key.is_empty() {
        return super::status::failed();
    }

    let mut params: Vec<(String, String)> = vec![
        ("apikey".into(), api_key),
        ("limit".into(), opts.limit.to_string()),
        ("offset".into(), "0".into()),
        (
            "cat".into(),
            if opts.media_type == "series" || (opts.season.is_some() && opts.episode.is_some()) {
                "5000".into()
            } else {
                "2000".into()
            },
        ),
        ("o".into(), "json".into()),
    ];

    if opts.media_type == "movie" && opts.imdb_id.is_some() {
        params.push(("t".into(), "movie".into()));
        params.push((
            "imdbid".into(),
            opts.imdb_id
                .as_deref()
                .unwrap_or("")
                .trim_start_matches("tt")
                .into(),
        ));
    } else if opts.media_type == "series" && opts.tvdb_id.is_some() {
        params.push(("t".into(), "tvsearch".into()));
        params.push(("tvdbid".into(), opts.tvdb_id.clone().unwrap_or_default()));
        if let Some(s) = opts.season {
            params.push(("season".into(), s.to_string()));
        }
        if let Some(e) = opts.episode {
            params.push(("ep".into(), e.to_string()));
        }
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
        let t = if opts.media_type == "series" {
            "tvsearch"
        } else if opts.media_type == "movie" {
            "movie"
        } else {
            "search"
        };
        params.push(("t".into(), t.into()));
        params.push(("q".into(), q));
    } else {
        return Vec::new();
    }

    let url = format!("{}/api", base_url);
    let limit_key = format!("hydra:{}", url);
    if super::status::blocked(&limit_key) {
        return super::status::failed();
    }
    let resp = match http
        .get(&url)
        .query(&params)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            super::status::http_failure("Hydra", &limit_key, r.status(), r.headers());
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
            tracing::warn!("[Hydra] request failed: {}", e.without_url());
            return super::status::failed();
        }
    };

    let headers = resp.headers().clone();
    let body = match resp.text().await {
        Ok(v) => v,
        Err(_) => return super::status::failed(),
    };
    let parsed = serde_json::from_str::<Value>(&body);
    let data: Value = match parsed {
        Ok(v) if v.get("error").is_none() && v.get("channel").is_some_and(|c| c.is_object()) => v,
        _ => {
            if super::status::is_limit_text(&body) {
                let secs = super::status::rate_limited(Some(&headers), &limit_key);
                tracing::warn!("[Hydra] Rate limited; backing off for {} seconds", secs);
            }
            return super::status::failed();
        }
    };
    super::status::clear(&limit_key);
    let Some(items_val) = data.pointer("/channel/item") else {
        return Vec::new();
    };
    let items: Vec<&Value> = match items_val {
        Value::Array(a) => a.iter().collect(),
        o @ Value::Object(_) => vec![o],
        Value::Null => Vec::new(),
        _ => return super::status::failed(),
    };
    let now = Utc::now();
    let flat: Vec<SearchResult> = items
        .into_iter()
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.to_string();
            let link = item.get("link")?.as_str()?.to_string();
            let guid = item
                .get("guid")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let indexer_name = item
                .get("attr")
                .and_then(|v| v.as_array())
                .and_then(|arr| {
                    arr.iter().find_map(|a| {
                        let name = a.pointer("/@attributes/name")?.as_str()?;
                        if name == "hydraIndexerName" {
                            a.pointer("/@attributes/value")?
                                .as_str()
                                .map(str::to_string)
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or_else(|| "NZBHydra2".into());
            let size = item
                .pointer("/enclosure/@attributes/length")
                .and_then(|v| {
                    v.as_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .or_else(|| v.as_u64())
                })
                .unwrap_or(0);
            let age = item
                .get("pubDate")
                .and_then(|v| v.as_f64())
                .and_then(|ts| DateTime::<Utc>::from_timestamp(ts as i64, 0))
                .map(|dt| now.signed_duration_since(dt).num_days().max(0))
                .unwrap_or(0);
            Some(SearchResult {
                guid,
                title: title.clone(),
                download_url: link,
                size,
                file_name: Some(title),
                indexer: Some(indexer_name),
                age,
                grabs: None,
                protocol: Some("usenet".into()),
                alternates: Vec::new(),
            })
        })
        .collect();
    filter_and_dedupe(flat, opts, false, false)
}
