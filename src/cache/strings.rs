//! Read, write, and delete cached string values.

use std::sync::Arc;
use std::time::Duration;

use super::*;

impl Cache {
    pub async fn set_string(&self, redis_url: &str, key: &str, val: &str, ttl_sec: u64) {
        self.forget_absent(key).await;
        self.l1_str
            .insert(
                key.to_string(),
                TtlEntry {
                    value: Arc::from(val),
                    ttl: Duration::from_secs(ttl_sec.max(1)),
                },
            )
            .await;
        if let Some(mut conn) = self.get_conn(redis_url).await {
            let _: Result<(), _> = redis::cmd("SETEX")
                .arg(key)
                .arg(ttl_sec)
                .arg(val)
                .query_async(&mut conn)
                .await;
        }
    }

    pub async fn get_string(&self, redis_url: &str, key: &str) -> Option<String> {
        if let Some(v) = self.l1_str.get(key).await {
            return Some(v.value.to_string());
        }
        if self.known_absent(key).await {
            return None;
        }
        let mut conn = self.get_conn(redis_url).await?;
        let val: Option<String> = redis::cmd("GET")
            .arg(key)
            .query_async(&mut conn)
            .await
            .ok()?;
        if let Some(ref s) = val {
            self.l1_str
                .insert(
                    key.to_string(),
                    TtlEntry {
                        value: Arc::from(s.as_str()),
                        ttl: Duration::from_secs(NZB_TOKEN_TTL_SEC),
                    },
                )
                .await;
        } else {
            self.remember_absent(key).await;
        }
        val
    }

    pub async fn del(&self, redis_url: &str, key: &str) {
        self.forget_absent(key).await;
        self.l1_str.invalidate(key).await;
        self.l1_json.invalidate(key).await;
        if let Some(mut conn) = self.get_conn(redis_url).await {
            let _: Result<(), _> = redis::cmd("DEL").arg(key).query_async(&mut conn).await;
        }
    }
}
