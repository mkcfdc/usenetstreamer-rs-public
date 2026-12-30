//! Store and retrieve NNTP server records.

use rusqlite::params;

use super::*;

impl Db {
    pub fn get_all_nntp_servers(&self) -> Vec<NntpServer> {
        let conn = self.conn.lock().expect("db lock");
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, name, host, port, username, password, ssl, connection_count, priority, active
             FROM nntp_servers ORDER BY priority ASC, name ASC",
        ) else {
            return Vec::new();
        };
        stmt.query_map([], |row| {
            Ok(NntpServer {
                id: row.get(0)?,
                name: row.get(1)?,
                host: row.get(2)?,
                port: row.get(3)?,
                username: row.get(4)?,
                password: row.get(5)?,
                ssl: row.get(6)?,
                connection_count: row.get(7)?,
                priority: row.get(8)?,
                active: row.get(9)?,
            })
        })
        .ok()
        .map(|it| it.filter_map(|r| r.ok()).collect())
        .unwrap_or_default()
    }

    pub fn add_nntp_server(&self, s: &NewNntpServer) -> Result<i64, String> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "INSERT INTO nntp_servers (name, host, port, username, password, ssl, connection_count, priority, active)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1)",
            params![
                s.name.trim(),
                s.host.trim(),
                s.port,
                s.username.as_deref().filter(|u| !u.is_empty()),
                s.password.as_deref().filter(|p| !p.is_empty()),
                s.ssl,
                s.connection_count.clamp(1, 32),
                s.priority
            ],
        )
        .map_err(|e| format!("sqlite add_nntp_server: {}", e))?;
        Ok(conn.last_insert_rowid())
    }

    pub fn remove_nntp_server(&self, id: i64) -> Result<usize, String> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute("DELETE FROM nntp_servers WHERE id = ?1", params![id])
            .map_err(|e| format!("sqlite remove_nntp_server: {}", e))
    }

    pub fn toggle_nntp_server(&self, id: i64, active: bool) -> Result<usize, String> {
        let conn = self.conn.lock().expect("db lock");
        conn.execute(
            "UPDATE nntp_servers SET active = ?1 WHERE id = ?2",
            params![if active { 1 } else { 0 }, id],
        )
        .map_err(|e| format!("sqlite toggle_nntp_server: {}", e))
    }

    /// Build Stremio NNTP server URLs (ONLY used when OFFICIAL_SERVER_COMPAT=true).
    pub fn get_active_nntp_server_urls(&self) -> Vec<String> {
        let mut urls = Vec::new();
        for row in self.get_all_nntp_servers() {
            if row.active != 1 {
                continue;
            }
            let proto = if row.ssl == 1 { "nntps" } else { "nntp" };
            let auth = match (row.username.as_deref(), row.password.as_deref()) {
                (Some(u), Some(p)) if !u.is_empty() && !p.is_empty() => format!(
                    "{}:{}@",
                    percent_encoding::utf8_percent_encode(u, percent_encoding::NON_ALPHANUMERIC),
                    percent_encoding::utf8_percent_encode(p, percent_encoding::NON_ALPHANUMERIC)
                ),
                (Some(u), _) if !u.is_empty() => format!(
                    "{}@",
                    percent_encoding::utf8_percent_encode(u, percent_encoding::NON_ALPHANUMERIC)
                ),
                _ => String::new(),
            };
            let conns = row.connection_count.max(1);
            urls.push(format!(
                "{}://{}{}:{}/{}",
                proto, auth, row.host, row.port, conns
            ));
        }
        urls
    }
}
