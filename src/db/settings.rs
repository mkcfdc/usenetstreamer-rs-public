//! Persistent settings with environment overrides and a short-lived cache.

use rusqlite::params;
use std::time::Instant;

use super::*;

impl Db {
    /// Env var (even empty) takes precedence over SQLite, which takes precedence over default.
    pub fn get_or_set_setting(&self, key: &str, default_val: &str, description: &str) -> String {
        if let Ok(env_val) = std::env::var(key) {
            return env_val;
        }
        if let Ok(cache) = self.settings_cache.read() {
            if let Some((val, exp)) = cache.get(key) {
                if *exp > Instant::now() {
                    return val.clone();
                }
            }
        }
        let val = {
            let conn = self.conn.lock().expect("db lock");
            let existing: Option<String> = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    params![key],
                    |row| row.get::<_, Option<String>>(0),
                )
                .ok()
                .flatten();
            if let Some(v) = existing {
                v
            } else {
                let _ = conn.execute(
                    "INSERT OR IGNORE INTO settings (key, value, description) VALUES (?1, ?2, ?3)",
                    params![key, default_val, description],
                );
                default_val.to_string()
            }
        };
        if let Ok(mut cache) = self.settings_cache.write() {
            cache.insert(
                key.to_string(),
                (val.clone(), Instant::now() + SETTINGS_TTL),
            );
        }
        val
    }

    pub fn update_setting(&self, key: &str, value: &str) -> Result<(), String> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )
        .map_err(|e| format!("sqlite update_setting: {}", e))?;
        if let Ok(mut cache) = self.settings_cache.write() {
            cache.insert(
                key.to_string(),
                (value.to_string(), Instant::now() + SETTINGS_TTL),
            );
        }
        Ok(())
    }
}
