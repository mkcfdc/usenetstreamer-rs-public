//! Read and write RedisJSON values with plain Redis fallback.

use redis::aio::ConnectionManager;
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;
use std::time::Duration;

use super::*;

impl Cache {
    /// Store JSON compatible with Deno's RedisJSON `JSON.SET key $ <json>` + `EXPIRE`.
    /// Falls back to plain `SETEX` if ReJSON is unavailable.
    pub async fn set_json<T: Serialize>(&self, redis_url: &str, key: &str, val: &T, ttl_sec: u64) {
        let Ok(payload) = serde_json::to_string(val) else {
            return;
        };
        self.forget_absent(key).await;
        self.l1_json
            .insert(
                key.to_string(),
                TtlEntry {
                    value: Arc::from(payload.as_str()),
                    ttl: Duration::from_secs(ttl_sec.max(1)),
                },
            )
            .await;
        if let Some(mut conn) = self.get_conn(redis_url).await {
            let mut pipe = redis::Pipeline::with_capacity(2);
            pipe.cmd("JSON.SET").arg(key).arg("$").arg(&payload);
            pipe.cmd("EXPIRE").arg(key).arg(ttl_sec);
            match pipe.query_async::<Vec<redis::Value>>(&mut conn).await {
                Ok(values)
                    if values
                        .first()
                        .is_some_and(|v| redis::from_redis_value::<String>(v).is_ok()) => {}
                Err(e) if e.is_io_error() => {}
                _ => write_json(&mut conn, key, &payload, ttl_sec).await,
            }
        }
    }

    /// Read JSON from L1 or Redis (supports both RedisJSON `JSON.GET key $` and plain `GET`).
    pub async fn get_json<T: DeserializeOwned>(&self, redis_url: &str, key: &str) -> Option<T> {
        if let Some(raw) = self.l1_json.get(key).await {
            if let Ok(parsed) = serde_json::from_str::<T>(&raw.value) {
                return Some(parsed);
            }
        }
        if self.known_absent(key).await {
            return None;
        }
        let mut conn = self.get_conn(redis_url).await?;
        let raw_opt: Option<String> = match redis::cmd("JSON.GET")
            .arg(key)
            .arg("$")
            .query_async::<Option<String>>(&mut conn)
            .await
        {
            Ok(v) => v,
            Err(_) => redis::cmd("GET")
                .arg(key)
                .query_async::<Option<String>>(&mut conn)
                .await
                .ok()
                .flatten(),
        };
        if raw_opt.is_none() {
            self.remember_absent(key).await;
        }
        let raw = raw_opt?;
        // RedisJSON JSON.GET with "$" returns a JSON array wrapping the root object: "[{...}]"
        let unwrapped = unwrap_redis_json_array(&raw);
        let parsed = serde_json::from_str::<T>(&unwrapped).ok()?;
        self.l1_json
            .insert(
                key.to_string(),
                TtlEntry {
                    value: Arc::from(unwrapped),
                    ttl: Duration::from_secs(SEARCH_TTL_SEC),
                },
            )
            .await;
        Some(parsed)
    }

    /// Prefer shared Redis for searches so results written by the Deno add-on
    /// are immediately visible. Use local memory only when Redis is unavailable.
    pub async fn get_shared_search<T: DeserializeOwned>(
        &self,
        redis_url: &str,
        key: &str,
    ) -> Option<(T, &'static str)> {
        if let Some(mut conn) = self.get_conn(redis_url).await {
            let json: Result<Option<String>, _> = redis::cmd("JSON.GET")
                .arg(key)
                .arg("$")
                .query_async(&mut conn)
                .await;
            let raw = match json {
                Ok(v) => Ok(v),
                Err(e) if !e.is_io_error() => {
                    redis::cmd("GET")
                        .arg(key)
                        .query_async::<Option<String>>(&mut conn)
                        .await
                }
                Err(e) => Err(e),
            };
            if let Ok(v) = raw {
                let unwrapped = unwrap_redis_json_array(&v?);
                return match serde_json::from_str::<T>(&unwrapped) {
                    Ok(parsed) => Some((parsed, "redis")),
                    Err(_) => {
                        tracing::warn!("Could not decode shared Redis search results");
                        None
                    }
                };
            }
        }
        if let Some(raw) = self.l1_json.get(key).await {
            if let Ok(parsed) = serde_json::from_str::<T>(&raw.value) {
                return Some((parsed, "memory"));
            }
        }
        None
    }
}

pub(super) async fn write_json(
    conn: &mut ConnectionManager,
    key: &str,
    payload: &str,
    ttl_sec: u64,
) {
    let ok: Result<String, _> = redis::cmd("JSON.SET")
        .arg(key)
        .arg("$")
        .arg(payload)
        .query_async(conn)
        .await;
    if ok.is_ok() {
        let _: Result<(), _> = redis::cmd("EXPIRE")
            .arg(key)
            .arg(ttl_sec)
            .query_async(conn)
            .await;
    } else {
        let _: Result<(), _> = redis::cmd("SETEX")
            .arg(key)
            .arg(ttl_sec)
            .arg(payload)
            .query_async(conn)
            .await;
    }
}

pub(super) fn unwrap_redis_json_array(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(serde_json::Value::Array(mut arr)) =
        serde_json::from_str::<serde_json::Value>(trimmed)
    {
        if arr.len() == 1 {
            if let Ok(s) = serde_json::to_string(&arr.remove(0)) {
                return s;
            }
        }
    }
    trimmed.to_string()
}
