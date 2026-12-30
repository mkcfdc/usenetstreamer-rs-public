//! Cinemeta and TMDB metadata lookup with Redis + L1 caching.

use crate::cache::{keys, Cache, CINEMETA_TTL_SEC};
use crate::config::Config;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MediaMetadata {
    pub name: String,
    #[serde(default, deserialize_with = "flexible_year")]
    pub year: String,
    #[serde(rename = "imdbId", default, deserialize_with = "flexible_id")]
    pub imdb_id: Option<String>,
    #[serde(rename = "tvdbId", default, deserialize_with = "flexible_id")]
    pub tvdb_id: Option<String>,
    #[serde(rename = "tmdbId", default, deserialize_with = "flexible_id")]
    pub tmdb_id: Option<String>,
}

// Deno may store numeric identifiers in the shared Redis cache.
fn flexible_id<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    let v = Option::<Value>::deserialize(d)?;
    Ok(val_to_string(v.as_ref()))
}

fn flexible_year<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(flexible_id(d)?.unwrap_or_default())
}

fn val_to_string(v: Option<&Value>) -> Option<String> {
    match v {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

pub async fn get_media_metadata(
    http: &reqwest::Client,
    cfg: &Config,
    cache: &Cache,
    media_type: &str,
    requested_id: &str,
) -> Result<MediaMetadata, String> {
    let redis_url = cfg.redis_url();
    let ckey = keys::cinemeta(media_type, requested_id);
    if let Some(hit) = cache.get_json::<MediaMetadata>(&redis_url, &ckey).await {
        return Ok(hit);
    }

    let meta = if let Some(tmdb_id) = requested_id.strip_prefix("tmdb:") {
        fetch_tmdb(http, cfg, media_type, tmdb_id).await?
    } else {
        fetch_cinemeta(http, cfg, media_type, requested_id).await?
    };

    cache
        .set_json(&redis_url, &ckey, &meta, CINEMETA_TTL_SEC)
        .await;
    Ok(meta)
}

async fn fetch_cinemeta(
    http: &reqwest::Client,
    cfg: &Config,
    media_type: &str,
    imdb_id: &str,
) -> Result<MediaMetadata, String> {
    let url = format!(
        "{}/{}/{}.json",
        cfg.cinemeta_url().trim_end_matches('/'),
        media_type,
        imdb_id
    );
    let resp = http
        .get(&url)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("cinemeta fetch failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("cinemeta HTTP {}", resp.status().as_u16()));
    }
    let data: Value = resp
        .json()
        .await
        .map_err(|e| format!("cinemeta json: {}", e))?;
    let meta = data
        .get("meta")
        .ok_or_else(|| "cinemeta response missing meta".to_string())?;
    let name = meta
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "cinemeta missing name".to_string())?
        .to_string();
    let id = meta.get("id").and_then(|v| v.as_str()).unwrap_or(imdb_id);
    let year = val_to_string(meta.get("year")).unwrap_or_default();
    let imdb = val_to_string(meta.get("imdb_id")).or_else(|| Some(id.to_string()));
    let tvdb = val_to_string(meta.pointer("/ids/tvdb"))
        .or_else(|| val_to_string(meta.get("tvdb_id")))
        .or_else(|| val_to_string(meta.pointer("/externals/tvdb")));
    let tmdb = val_to_string(meta.pointer("/ids/tmdb"))
        .or_else(|| val_to_string(meta.get("tmdb_id")))
        .or_else(|| val_to_string(meta.pointer("/externals/tmdb")));

    Ok(MediaMetadata {
        name,
        year,
        imdb_id: imdb,
        tvdb_id: tvdb,
        tmdb_id: tmdb,
    })
}

async fn fetch_tmdb(
    http: &reqwest::Client,
    cfg: &Config,
    media_type: &str,
    tmdb_id: &str,
) -> Result<MediaMetadata, String> {
    let api_key = cfg.tmdb_api_key();
    if api_key.is_empty() {
        return Err("TMDB_API_KEY is not configured".into());
    }
    let endpoint = if media_type == "movie" {
        format!("movie/{}", tmdb_id)
    } else {
        format!("tv/{}", tmdb_id)
    };
    let url = format!("{}/{}", cfg.tmdb_api_base().trim_end_matches('/'), endpoint);
    let resp = http
        .get(&url)
        .query(&[
            ("api_key", api_key.as_str()),
            ("append_to_response", "external_ids"),
        ])
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| format!("tmdb fetch failed: {}", e.without_url()))?;
    if !resp.status().is_success() {
        return Err(format!("tmdb HTTP {}", resp.status().as_u16()));
    }
    let data: Value = resp.json().await.map_err(|e| format!("tmdb json: {}", e))?;
    let name = if media_type == "movie" {
        data.get("title")
    } else {
        data.get("name")
    }
    .and_then(|v| v.as_str())
    .unwrap_or("Unknown")
    .to_string();
    let date_field = if media_type == "movie" {
        "release_date"
    } else {
        "first_air_date"
    };
    let year = data
        .get(date_field)
        .and_then(|v| v.as_str())
        .map(|s| s.chars().take(4).collect::<String>())
        .unwrap_or_default();
    let ext = data.get("external_ids");
    let tvdb = ext.and_then(|e| val_to_string(e.get("tvdb_id")));
    let imdb = ext
        .and_then(|e| val_to_string(e.get("imdb_id")))
        .or_else(|| val_to_string(data.get("imdb_id")));

    Ok(MediaMetadata {
        name,
        year,
        imdb_id: imdb,
        tvdb_id: tvdb,
        tmdb_id: Some(tmdb_id.to_string()),
    })
}
