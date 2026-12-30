//! Database records for indexers and NNTP servers.

use serde::{Deserialize, Serialize};

#[derive(Clone, Serialize, Deserialize)]
pub struct Indexer {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub api_key: String,
    pub enabled: i64,
}

impl std::fmt::Debug for Indexer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Indexer")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("api_key", &"[REDACTED]")
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct NntpServer {
    pub id: i64,
    pub name: String,
    pub host: String,
    pub port: i64,
    pub username: Option<String>,
    pub password: Option<String>,
    pub ssl: i64,
    pub connection_count: i64,
    pub priority: i64,
    pub active: i64,
}

impl std::fmt::Debug for NntpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NntpServer")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username.as_ref().map(|_| "[REDACTED]"))
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field("ssl", &self.ssl)
            .field("connection_count", &self.connection_count)
            .field("priority", &self.priority)
            .field("active", &self.active)
            .finish()
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct NewNntpServer {
    pub name: String,
    pub host: String,
    pub port: i64,
    pub username: Option<String>,
    pub password: Option<String>,
    pub ssl: i64,
    pub connection_count: i64,
    pub priority: i64,
}
