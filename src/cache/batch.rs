//! Pipelined Redis operations for multiple cache entries.

use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;
use std::time::Duration;

use super::*;

impl Cache {
    /// Fetch several strings in one Redis pipeline, preserving individual fallback behavior.
    pub async fn get_strings(&self, redis_url: &str, keys: &[String]) -> Vec<Option<String>> {
        let mut out: Vec<Option<String>> = vec![None; keys.len()];
        let mut missing = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            if let Some(v) = self.l1_str.get(key).await {
                out[i] = Some(v.value.to_string());
            } else if !self.known_absent(key).await {
                missing.push(i);
            }
        }
        if missing.is_empty() {
            return out;
        }
        if missing.len() == 1 {
            let i = missing[0];
            out[i] = self.get_string(redis_url, &keys[i]).await;
            return out;
        }
        let Some(mut conn) = self.get_conn(redis_url).await else {
            return out;
        };
        let mut pipe = redis::Pipeline::with_capacity(missing.len());
        for &i in &missing {
            pipe.cmd("GET").arg(&keys[i]);
        }
        match pipe.query_async::<Vec<redis::Value>>(&mut conn).await {
            Ok(values) if values.len() == missing.len() => {
                for (i, v) in missing.into_iter().zip(values) {
                    match redis::from_owned_redis_value::<Option<String>>(v) {
                        Ok(Some(s)) => {
                            self.l1_str
                                .insert(
                                    keys[i].clone(),
                                    TtlEntry {
                                        value: Arc::from(s.as_str()),
                                        ttl: Duration::from_secs(NZB_TOKEN_TTL_SEC),
                                    },
                                )
                                .await;
                            out[i] = Some(s);
                        }
                        Ok(None) => self.remember_absent(&keys[i]).await,
                        Err(_) => {}
                    }
                }
            }
            Err(e) if e.is_io_error() => {}
            _ => {
                // A pipeline fails as a whole if one key has the wrong type.
                for i in missing {
                    out[i] = self.get_string(redis_url, &keys[i]).await;
                }
            }
        }
        out
    }

    /// Read several JSON values in one pipeline.
    pub async fn get_json_batch<T: DeserializeOwned>(
        &self,
        redis_url: &str,
        keys: &[String],
    ) -> Vec<Option<T>> {
        let mut out: Vec<Option<T>> = std::iter::repeat_with(|| None).take(keys.len()).collect();
        let mut missing = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            if let Some(raw) = self.l1_json.get(key).await {
                if let Ok(parsed) = serde_json::from_str::<T>(&raw.value) {
                    out[i] = Some(parsed);
                    continue;
                }
            }
            if !self.known_absent(key).await {
                missing.push(i);
            }
        }
        if missing.is_empty() {
            return out;
        }
        if missing.len() == 1 {
            let i = missing[0];
            out[i] = self.get_json(redis_url, &keys[i]).await;
            return out;
        }
        let Some(mut conn) = self.get_conn(redis_url).await else {
            return out;
        };
        let mut pipe = redis::Pipeline::with_capacity(missing.len());
        for &i in &missing {
            pipe.cmd("JSON.GET").arg(&keys[i]).arg("$");
        }
        match pipe.query_async::<Vec<redis::Value>>(&mut conn).await {
            Ok(values) if values.len() == missing.len() => {
                for (i, v) in missing.into_iter().zip(values) {
                    match redis::from_owned_redis_value::<Option<String>>(v) {
                        Ok(Some(raw)) => {
                            let unwrapped = unwrap_redis_json_array(&raw);
                            if let Ok(parsed) = serde_json::from_str::<T>(&unwrapped) {
                                self.l1_json
                                    .insert(
                                        keys[i].clone(),
                                        TtlEntry {
                                            value: Arc::from(unwrapped),
                                            ttl: Duration::from_secs(SEARCH_TTL_SEC),
                                        },
                                    )
                                    .await;
                                out[i] = Some(parsed);
                            }
                        }
                        Ok(None) => self.remember_absent(&keys[i]).await,
                        Err(_) => out[i] = self.get_json(redis_url, &keys[i]).await,
                    }
                }
            }
            _ => {
                for i in missing {
                    out[i] = self.get_json(redis_url, &keys[i]).await;
                }
            }
        }
        out
    }

    /// Store several JSON values and their expirations in one Redis pipeline.
    pub async fn set_json_batch<T: Serialize>(
        &self,
        redis_url: &str,
        entries: &[(String, T)],
        ttl_sec: u64,
    ) {
        let mut payloads: Vec<(&str, String)> = Vec::with_capacity(entries.len());
        for (key, val) in entries {
            let Ok(payload) = serde_json::to_string(val) else {
                continue;
            };
            self.forget_absent(key).await;
            self.l1_json
                .insert(
                    key.clone(),
                    TtlEntry {
                        value: Arc::from(payload.as_str()),
                        ttl: Duration::from_secs(ttl_sec.max(1)),
                    },
                )
                .await;
            payloads.push((key.as_str(), payload));
        }
        if payloads.is_empty() {
            return;
        }
        if let Some(mut conn) = self.get_conn(redis_url).await {
            let mut pipe = redis::Pipeline::with_capacity(payloads.len() * 2);
            for (key, payload) in &payloads {
                pipe.cmd("JSON.SET").arg(*key).arg("$").arg(payload);
                pipe.cmd("EXPIRE").arg(*key).arg(ttl_sec);
            }
            let retry = match pipe.query_async::<Vec<redis::Value>>(&mut conn).await {
                Ok(values) => {
                    values.len() != payloads.len() * 2
                        || values
                            .iter()
                            .step_by(2)
                            .any(|v| redis::from_redis_value::<String>(v).is_err())
                }
                Err(e) => !e.is_io_error(),
            };
            if retry {
                // Preserve per-key fallback to plain SETEX when RedisJSON is unavailable.
                for (key, payload) in payloads {
                    write_json(&mut conn, key, &payload, ttl_sec).await;
                }
            }
        }
    }
}

impl Cache {
    /// Remaining TTL in seconds for each key (-1: no expiry, -2: missing).
    /// `None` when Redis is unavailable.
    pub async fn ttl_batch(&self, redis_url: &str, keys: &[String]) -> Vec<Option<i64>> {
        let none = || vec![None; keys.len()];
        if keys.is_empty() {
            return Vec::new();
        }
        let Some(mut conn) = self.get_conn(redis_url).await else {
            return none();
        };
        let mut pipe = redis::Pipeline::with_capacity(keys.len());
        for key in keys {
            pipe.cmd("TTL").arg(key);
        }
        match pipe.query_async::<Vec<i64>>(&mut conn).await {
            Ok(values) if values.len() == keys.len() => values.into_iter().map(Some).collect(),
            _ => none(),
        }
    }
}
