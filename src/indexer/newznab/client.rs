//! Fetch and decode responses from individual Newznab indexers.

use crate::db::Indexer;
use crate::indexer::SearchResult;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::time::Duration;

use super::*;

pub(super) const MOVIE_CATEGORIES: &str = "2000,2030,2040";
pub(super) const TV_CATEGORIES: &str = "5000,5030,5040";

pub(super) fn parse_size(item: &Value) -> u64 {
    if let Some(len) = item
        .pointer("/enclosure/@attributes/length")
        .or_else(|| item.pointer("/enclosure/length"))
        .or_else(|| item.get("size"))
    {
        if let Some(n) = len.as_u64() {
            return n;
        }
        if let Some(s) = len.as_str() {
            if let Ok(n) = s.parse::<u64>() {
                return n;
            }
        }
    }
    0
}

pub(super) fn parse_guid(item: &Value) -> Option<String> {
    match item.get("guid") {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Object(m)) => m
            .get("text")
            .or_else(|| m.get("#text"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        _ => None,
    }
}

pub(super) fn parse_age_days(item: &Value, now: DateTime<Utc>) -> i64 {
    if let Some(s) = item.get("pubDate").and_then(|v| v.as_str()) {
        if let Ok(dt) = DateTime::parse_from_rfc2822(s).or_else(|_| DateTime::parse_from_rfc3339(s))
        {
            let diff = now.signed_duration_since(dt.with_timezone(&Utc));
            return diff.num_days().max(0);
        }
    }
    if let Some(ts) = item.get("pubDate").and_then(|v| v.as_f64()) {
        if let Some(dt) = DateTime::<Utc>::from_timestamp(ts as i64, 0) {
            return now.signed_duration_since(dt).num_days().max(0);
        }
    }
    0
}

pub(super) async fn fetch_remote(
    http: &reqwest::Client,
    indexer: &Indexer,
    base_params: &[(String, String)],
    now: DateTime<Utc>,
) -> Vec<SearchResult> {
    let mut params = base_params.to_vec();
    params.push(("apikey".into(), indexer.api_key.clone()));
    let url = format!("{}/api", indexer.url.trim_end_matches('/'));
    let limit_key = format!("newznab:{}:{}", indexer.id, url);
    if crate::indexer::status::blocked(&limit_key) {
        crate::http::trace::indexer_status("backoff");
        crate::indexer::status::mark_failed();
        return Vec::new();
    }
    let fail = || {
        crate::indexer::status::mark_failed();
        crate::http::trace::indexer_error();
        Vec::new()
    };
    let rate_limit = |headers: &reqwest::header::HeaderMap| {
        let secs = crate::indexer::status::rate_limited(Some(headers), &limit_key);
        crate::http::trace::indexer_status("rate_limited");
        tracing::warn!(
            "[{}] Newznab rate limited; backing off for {} seconds",
            indexer.name,
            secs
        );
    };
    let resp = match http
        .get(&url)
        .header("Accept", "application/json")
        .query(&params)
        .timeout(Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(
                "[{}] Newznab request failed: {}",
                indexer.name,
                e.without_url()
            );
            return fail();
        }
    };
    let status = resp.status();
    crate::http::trace::indexer_http(status.as_u16());
    let mut headers = reqwest::header::HeaderMap::new();
    for v in resp.headers().get_all(reqwest::header::RETRY_AFTER) {
        headers.append(reqwest::header::RETRY_AFTER, v.clone());
    }
    if status.as_u16() == 429 {
        rate_limit(&headers);
        return fail();
    }
    let body = match resp.bytes().await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(
                "[{}] Newznab body read failed: {}",
                indexer.name,
                e.without_url()
            );
            return fail();
        }
    };
    let text = String::from_utf8_lossy(&body);
    let trimmed = text
        .trim_start()
        .trim_start_matches('\u{feff}')
        .trim_start();

    let data: Value = if trimmed.starts_with('<') {
        if let Some((code, desc)) = xml_error(trimmed) {
            if code == "429" || crate::indexer::status::is_limit_text(&desc) {
                rate_limit(&headers);
            }
            tracing::warn!(
                "[{}] Newznab error {}: {}",
                indexer.name,
                safe_code(&code),
                safe_error(&desc)
            );
            return fail();
        }
        if !status.is_success() {
            if crate::indexer::status::is_limit_text(trimmed) {
                rate_limit(&headers);
            }
            tracing::warn!("[{}] Newznab HTTP {}", indexer.name, status.as_u16());
            return fail();
        }
        match parse_newznab_xml(trimmed) {
            Some(v) => v,
            None => {
                let lower = trimmed.to_ascii_lowercase();
                if (lower.contains("<rss") || lower.contains("<channel"))
                    && lower.contains("</channel>")
                {
                    crate::indexer::status::clear(&limit_key);
                    return Vec::new();
                }
                tracing::warn!("[{}] Newznab XML response is invalid", indexer.name);
                return fail();
            }
        }
    } else {
        let parsed = serde_json::from_str::<Value>(trimmed);
        if let Ok(v) = &parsed {
            if let Some(err) = v.get("error") {
                let desc = err.to_string();
                if crate::indexer::status::is_limit_text(&desc) {
                    rate_limit(&headers);
                }
                tracing::warn!("[{}] Newznab returned an API error", indexer.name);
                return fail();
            }
        }
        if !status.is_success() {
            if crate::indexer::status::is_limit_text(trimmed) {
                rate_limit(&headers);
            }
            tracing::warn!("[{}] Newznab HTTP {}", indexer.name, status.as_u16());
            return fail();
        }
        match parsed {
            Ok(v) if v.get("channel").is_some_and(|c| c.is_object()) => v,
            Ok(_) => {
                if crate::indexer::status::is_limit_text(trimmed) {
                    rate_limit(&headers);
                }
                tracing::warn!("[{}] Newznab response has no channel", indexer.name);
                return fail();
            }
            Err(e) => {
                tracing::warn!("[{}] Newznab JSON parse failed: {}", indexer.name, e);
                return fail();
            }
        }
    };
    crate::indexer::status::clear(&limit_key);
    let Some(items_val) = data.pointer("/channel/item") else {
        return Vec::new();
    };
    let raw_items: Vec<&Value> = match items_val {
        Value::Array(arr) => arr.iter().collect(),
        obj @ Value::Object(_) => vec![obj],
        Value::Null => Vec::new(),
        _ => return fail(),
    };

    raw_items
        .into_iter()
        .filter_map(|item| {
            let title = item.get("title")?.as_str()?.to_string();
            let link = item.get("link")?.as_str()?.to_string();
            Some(SearchResult {
                guid: parse_guid(item),
                title: title.clone(),
                download_url: link,
                size: parse_size(item),
                file_name: Some(title),
                indexer: Some(indexer.name.clone()),
                age: parse_age_days(item, now),
                grabs: item.get("grabs").and_then(|v| v.as_i64()),
                protocol: Some("usenet".into()),
            })
        })
        .collect()
}
