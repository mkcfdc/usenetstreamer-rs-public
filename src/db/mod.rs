//! SQLite persistence matching the Deno UsenetStreamer schema (nzb_indexers.db).

use rusqlite::Connection;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, Instant};

const SETTINGS_TTL: Duration = Duration::from_secs(5);

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS indexers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    url TEXT NOT NULL,
    api_key TEXT NOT NULL,
    enabled INTEGER DEFAULT 1
) STRICT;

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT,
    description TEXT
) STRICT;

CREATE TABLE IF NOT EXISTS nntp_servers (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    host TEXT NOT NULL,
    port INTEGER NOT NULL,
    username TEXT,
    password TEXT,
    ssl INTEGER NOT NULL DEFAULT 1,
    connection_count INTEGER NOT NULL DEFAULT 4,
    priority INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 1,
    created_at TEXT NOT NULL DEFAULT (STRFTIME('%Y-%m-%d %H:%M:%S', 'now')),
    updated_at TEXT NOT NULL DEFAULT (STRFTIME('%Y-%m-%d %H:%M:%S', 'now'))
) STRICT;

CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    email TEXT UNIQUE NOT NULL,
    password_hash TEXT NOT NULL,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP
);
"#;

const PRAGMAS_SQL: &str = r#"
PRAGMA journal_mode = WAL;
PRAGMA busy_timeout = 5000;
PRAGMA synchronous = NORMAL;
"#;

pub struct Db {
    conn: Mutex<Connection>,
    settings_cache: RwLock<HashMap<String, (String, Instant)>>,
    pub path: PathBuf,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("create data dir failed: {}", e))?;
        }
        let conn = Connection::open(path).map_err(|e| format!("sqlite open: {}", e))?;
        conn.execute_batch(PRAGMAS_SQL)
            .map_err(|e| format!("sqlite pragmas: {}", e))?;
        conn.execute_batch(SCHEMA_SQL)
            .map_err(|e| format!("sqlite schema: {}", e))?;
        Ok(Self {
            conn: Mutex::new(conn),
            settings_cache: RwLock::new(HashMap::new()),
            path: path.to_path_buf(),
        })
    }
}

mod budget;
pub(crate) use budget::*;
pub use budget::{ApiRequestKind, BudgetKey};
mod indexers;
mod models;
mod nntp;
mod settings;

pub use models::{Indexer, NewNntpServer, NntpServer};
