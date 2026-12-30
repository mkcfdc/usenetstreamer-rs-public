//! Store and retrieve indexer records.

use rusqlite::params;

use super::*;

impl Db {
    pub fn get_enabled_indexers(&self) -> Vec<Indexer> {
        let conn = self.conn.lock().expect("db lock");
        let Ok(mut stmt) =
            conn.prepare("SELECT id, name, url, api_key, enabled FROM indexers WHERE enabled = 1 ORDER BY id ASC")
        else {
            return Vec::new();
        };
        stmt.query_map([], |row| {
            Ok(Indexer {
                id: row.get(0)?,
                name: row.get(1)?,
                url: row.get(2)?,
                api_key: row.get(3)?,
                enabled: row.get(4)?,
            })
        })
        .ok()
        .map(|it| it.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn get_all_indexers(&self) -> Vec<Indexer> {
        let conn = self.conn.lock().expect("db lock");
        let Ok(mut stmt) =
            conn.prepare("SELECT id, name, url, api_key, enabled FROM indexers ORDER BY id ASC")
        else {
            return Vec::new();
        };
        stmt.query_map([], |row| {
            Ok(Indexer {
                id: row.get(0)?,
                name: row.get(1)?,
                url: row.get(2)?,
                api_key: row.get(3)?,
                enabled: row.get(4)?,
            })
        })
        .ok()
        .map(|it| it.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn add_indexer(&self, name: &str, url: &str, api_key: &str) -> Result<i64, String> {
        let clean_url = url.trim().trim_end_matches('/');
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO indexers (name, url, api_key, enabled) VALUES (?1, ?2, ?3, 1)",
            params![name.trim(), clean_url, api_key.trim()],
        )
        .map_err(|e| format!("sqlite add_indexer: {}", e))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn remove_indexer(&self, id: i64) -> Result<usize, String> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute("DELETE FROM indexers WHERE id = ?1", params![id])
            .map_err(|e| format!("sqlite remove_indexer: {}", e))
    }

    pub fn toggle_indexer(&self, id: i64, enabled: bool) -> Result<usize, String> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "UPDATE indexers SET enabled = ?1 WHERE id = ?2",
            params![if enabled { 1 } else { 0 }, id],
        )
        .map_err(|e| format!("sqlite toggle_indexer: {}", e))
    }
}
