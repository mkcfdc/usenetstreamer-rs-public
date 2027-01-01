//! Persistent per-indexer budget for background NZB downloads and API searches.

use super::Db;
use regex::Regex;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiRequestKind {
    User,
    Background,
}

#[derive(Clone, Debug)]
pub struct BudgetKey {
    key: String,
    name: String,
    pub(crate) backoff: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Quota {
    pub max: Option<u64>,
    pub current: Option<u64>,
    #[serde(skip)]
    remaining: Option<u64>,
}

const ROLLING_WINDOW_SECS: i64 = 86_400;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Usage {
    day: i64,
    name: String,
    background: u64,
    playback: u64,
    api_local: u64,
    grabs_local: u64,
    api_timestamps: Vec<i64>,
    api: Quota,
    grabs: Quota,
    generic: Quota,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Reported {
    api: Quota,
    grabs: Quota,
    generic: Quota,
}

impl Reported {
    pub(crate) fn is_empty(&self) -> bool {
        self.api == Quota::default()
            && self.grabs == Quota::default()
            && self.generic == Quota::default()
    }
}

fn now_secs() -> i64 {
    chrono::Utc::now().timestamp()
}

fn today() -> i64 {
    now_secs().div_euclid(86_400)
}

fn normalize(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn number(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

impl Reported {
    fn set(&mut self, key: &str, value: u64) {
        let k = normalize(key);
        match k.as_str() {
            "apicurrent" | "apiused" | "apiusage" | "currentapi" | "apihitscurrent"
            | "apirequestscurrent" => self.api.current = Some(value),
            "apimax" | "apilimit" | "apihitsmax" | "maxapi" | "apirequestsmax"
            | "dailyapilimit" => self.api.max = (value > 0).then_some(value),
            "apiremaining" => self.api.remaining = Some(value),
            "grabcurrent" | "grabscurrent" | "grabused" | "grabsused" | "currentgrabs"
            | "grabsusage" => self.grabs.current = Some(value),
            "grabmax" | "grabsmax" | "grablimit" | "grabslimit" | "maxgrabs" | "dailygrablimit" => {
                self.grabs.max = (value > 0).then_some(value)
            }
            "grabsremaining" | "grabremaining" => self.grabs.remaining = Some(value),
            _ => {}
        }
    }

    fn json(&mut self, v: &Value, depth: usize) {
        if depth > 8 {
            return;
        }
        match v {
            Value::Object(map) => {
                for (k, val) in map {
                    let n = normalize(k);
                    // Individual release items contain their own public "grabs" count.
                    if n == "item" || n == "items" || n == "file" {
                        continue;
                    }
                    if let Some(num) = number(val) {
                        self.set(k, num);
                    } else if n == "apilimits" || n == "userlimits" {
                        self.json(val, depth + 1);
                    } else if val.is_object() || val.is_array() {
                        if n == "grabs" && val.get("current").is_some() {
                            if let Some(c) = val.get("current").and_then(number) {
                                self.grabs.current = Some(c);
                            }
                            if let Some(m) =
                                val.get("max").or_else(|| val.get("limit")).and_then(number)
                            {
                                self.grabs.max = (m > 0).then_some(m);
                            }
                        } else {
                            self.json(val, depth + 1);
                        }
                    }
                }
            }
            Value::Array(a) => {
                for x in a {
                    self.json(x, depth + 1);
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn parse_limits(headers: &reqwest::header::HeaderMap, body: Option<&str>) -> Reported {
    let mut r = Reported::default();
    for (name, value) in headers {
        let Ok(value) = value.to_str() else { continue };
        let n = normalize(name.as_str());
        let num = value.trim().parse::<u64>().ok();
        match n.as_str() {
            "xratelimitlimit" | "ratelimitlimit" | "xapiratelimitlimit" => {
                r.generic.max = num.filter(|v| *v > 0)
            }
            "xratelimitremaining" | "ratelimitremaining" | "xapiratelimitremaining" => {
                r.generic.remaining = num
            }
            "xratelimitused" | "ratelimitused" => r.generic.current = num,
            "ratelimit" => {
                for part in value.split([',', ';']) {
                    if let Some((k, v)) = part.split_once('=') {
                        let v = v.trim().parse::<u64>().ok();
                        match k.trim() {
                            "limit" => r.generic.max = v.filter(|v| *v > 0),
                            "remaining" => r.generic.remaining = v,
                            _ => {}
                        }
                    }
                }
            }
            _ => {
                if let Some(num) = num {
                    let k = n
                        .strip_prefix("xratelimit")
                        .or_else(|| n.strip_prefix("ratelimit"))
                        .unwrap_or(&n);
                    let k = k
                        .strip_prefix('x')
                        .filter(|_| n.starts_with("xapi") || n.starts_with("xgrab"))
                        .unwrap_or(k);
                    r.set(k, num);
                }
            }
        }
    }

    let Some(body) = body else { return r };
    let body = body.trim_start_matches('\u{feff}').trim();
    if body.starts_with('{') {
        if body.to_ascii_lowercase().contains("api") || body.contains("grab") {
            if let Ok(v) = serde_json::from_str::<Value>(body) {
                r.json(&v, 0);
            }
        }
        return r;
    }
    if !body.contains('=') && !body.contains('<') {
        return r;
    }
    static FIELDS: OnceLock<Regex> = OnceLock::new();
    static ATTRS: OnceLock<Regex> = OnceLock::new();
    static TAGS: OnceLock<Regex> = OnceLock::new();
    static CHILDREN: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| {
        Regex::new(r"(?is)<(?:[a-z0-9_-]+:)?(?:apilimits|response|rss|channel|limits|caps)\b[^>]*>")
            .unwrap()
    });
    let attrs = ATTRS.get_or_init(|| {
        Regex::new(r#"(?i)([a-z0-9_:-]+)\s*=\s*(?:"([0-9]+)"|'([0-9]+)')"#).unwrap()
    });
    for tag in tags.find_iter(body) {
        for c in attrs.captures_iter(tag.as_str()) {
            let key = c[1].rsplit(':').next().unwrap_or(&c[1]);
            if let Some(v) = c.get(2).or_else(|| c.get(3)) {
                if let Ok(v) = v.as_str().parse() {
                    r.set(key, v);
                }
            }
        }
    }
    let children = CHILDREN.get_or_init(|| {
        Regex::new(r"(?is)<(?:[a-z0-9_-]+:)?(api[_-]?(?:current|max|limit|remaining|used)|grabs?[_-]?(?:current|max|limit|remaining|used))>\s*([0-9]+)\s*</").unwrap()
    });
    for c in children.captures_iter(body) {
        if let Ok(v) = c[2].parse() {
            r.set(&c[1], v);
        }
    }
    let fields = FIELDS.get_or_init(|| Regex::new(r"(?is)<(?:[a-z0-9_-]+:)?attr\b[^>]*>").unwrap());
    // Only attributes outside individual items describe the account.
    let prefix_end = body.find("<item").unwrap_or(body.len());
    for tag in fields.find_iter(&body[..prefix_end]) {
        static PAIR: OnceLock<Regex> = OnceLock::new();
        let pair = PAIR.get_or_init(|| {
            Regex::new(r#"(?i)name\s*=\s*["']([^"']+)["'][^>]*value\s*=\s*["']([0-9]+)["']"#)
                .unwrap()
        });
        if let Some(c) = pair.captures(tag.as_str()) {
            if let Ok(v) = c[2].parse() {
                r.set(&c[1], v);
            }
        }
    }
    r
}

impl Quota {
    fn merge(&mut self, other: &Quota) {
        if other.max.is_some() {
            self.max = other.max;
        }
        if other.current.is_some() {
            self.current = other.current;
        } else if let (Some(max), Some(rem)) = (self.max, other.remaining) {
            self.current = Some(max.saturating_sub(rem));
        }
    }
    fn increment(&mut self) {
        if let Some(c) = self.current.as_mut() {
            *c = c.saturating_add(1);
        }
    }
    fn used(&self, local: u64) -> u64 {
        self.current.unwrap_or(local)
    }
}

impl Usage {
    fn rollover(&mut self, day: i64) {
        if self.day != day {
            self.day = day;
            self.background = 0;
            self.playback = 0;
            self.api_local = 0;
            self.grabs_local = 0;
            self.api.current = None;
            self.grabs.current = None;
            self.generic.current = None;
        }
    }

    fn prune_api_window(&mut self, now: i64) {
        let cutoff = now.saturating_sub(ROLLING_WINDOW_SECS);
        self.api_timestamps.retain(|&ts| ts > cutoff);
    }

    fn rolling_api_used(&self, now: i64) -> u64 {
        let cutoff = now.saturating_sub(ROLLING_WINDOW_SECS);
        self.api_timestamps
            .iter()
            .filter(|&&ts| ts > cutoff)
            .count() as u64
    }

    /// Remaining API searches under configured per-indexer and reported limits.
    /// Uses a rolling 24-hour window when the indexer does not report its own counter/reset.
    fn api_remaining(
        &self,
        now: i64,
        configured_limit: Option<u64>,
        user_reserve: u64,
        kind: ApiRequestKind,
    ) -> (Option<u64>, Option<&'static str>) {
        let rolling = self.rolling_api_used(now);
        let effective_used = self.api.current.unwrap_or(rolling).max(rolling);
        let mut best_limit: Option<u64> = None;
        let mut best_rem: Option<u64> = None;
        let mut reason: Option<&'static str> = None;

        let mut check_cap = |cap: u64, used: u64, cap_reason: &'static str| {
            let raw_left = cap.saturating_sub(used);
            let effective_left = match kind {
                ApiRequestKind::User => raw_left,
                ApiRequestKind::Background => raw_left.saturating_sub(user_reserve),
            };
            if best_limit.is_none() || Some(cap) < best_limit {
                best_limit = Some(cap);
            }
            if best_rem.is_none() || Some(effective_left) < best_rem {
                best_rem = Some(effective_left);
                if effective_left == 0 {
                    reason = Some(match kind {
                        ApiRequestKind::User => cap_reason,
                        ApiRequestKind::Background if raw_left > 0 => "indexer-api-user-reserve",
                        ApiRequestKind::Background => cap_reason,
                    });
                }
            }
        };

        if let Some(cfg_max) = configured_limit {
            check_cap(cfg_max, effective_used, "indexer-api-limit");
        }
        if let Some(rep_max) = self.api.max {
            check_cap(rep_max, self.api.used(rolling), "indexer-api-limit");
        }
        if let Some(gen_max) = self.generic.max {
            check_cap(
                gen_max,
                self.generic.used(rolling.saturating_add(self.grabs_local)),
                "indexer-rate-limit",
            );
        }

        (best_rem, reason)
    }

    fn remaining(&self, limit: u64, pct: u64) -> (u64, Option<&'static str>) {
        let mut remaining = limit.saturating_sub(self.background);
        let mut reason = (remaining == 0).then_some("daily-budget");
        for (q, local, why) in [
            (&self.api, self.api_local, "indexer-api-limit"),
            (&self.grabs, self.grabs_local, "indexer-grab-limit"),
            (
                &self.generic,
                self.api_local.saturating_add(self.grabs_local),
                "indexer-rate-limit",
            ),
        ] {
            if let Some(max) = q.max {
                let stop = max.saturating_mul(pct).div_ceil(100);
                let left = stop.saturating_sub(q.used(local));
                if left < remaining || (left == 0 && reason.is_none()) {
                    remaining = left;
                    if left == 0 {
                        reason = Some(why);
                    }
                }
            }
        }
        (remaining, reason)
    }
}

fn ensure(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS indexer_budget (key TEXT PRIMARY KEY, data TEXT NOT NULL)",
    )
}

fn load(conn: &Connection, key: &BudgetKey) -> Result<Usage, String> {
    ensure(conn).map_err(|e| e.to_string())?;
    let data: Option<String> = conn
        .query_row(
            "SELECT data FROM indexer_budget WHERE key = ?1",
            params![key.key],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| e.to_string())?;
    let mut u = match data {
        Some(d) => serde_json::from_str::<Usage>(&d).map_err(|e| e.to_string())?,
        None => Usage {
            day: today(),
            ..Usage::default()
        },
    };
    u.rollover(today());
    u.name = key.name.clone();
    Ok(u)
}

fn save(conn: &Connection, key: &BudgetKey, u: &Usage) -> Result<(), String> {
    let data = serde_json::to_string(u).map_err(|e| e.to_string())?;
    conn.execute(
        "INSERT INTO indexer_budget(key,data) VALUES (?1,?2)
         ON CONFLICT(key) DO UPDATE SET data=excluded.data",
        params![key.key, data],
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

impl BudgetKey {
    pub fn indexer(i: &crate::db::Indexer) -> Self {
        let base = i.url.trim_end_matches('/');
        Self {
            key: crate::cache::md5_hex(&format!("indexer:{}:{}", i.id, base)),
            name: i.name.clone(),
            backoff: vec![format!("newznab:{}:{}/api", i.id, base)],
        }
    }

    pub(crate) fn resolve(
        db: &Db,
        indexer_name: Option<&str>,
        download_url: &str,
        redirected: Option<&str>,
    ) -> Self {
        let all = db.get_all_indexers();
        let host_of = |u: &str| {
            url::Url::parse(u).ok().and_then(|u| {
                u.host_str().map(|h| {
                    format!(
                        "{}:{}",
                        h.to_ascii_lowercase(),
                        u.port_or_known_default().unwrap_or(0)
                    )
                })
            })
        };
        let hosts: Vec<String> = std::iter::once(download_url)
            .chain(redirected)
            .filter_map(host_of)
            .collect();
        let by_host: Vec<&crate::db::Indexer> = all
            .iter()
            .filter(|i| host_of(&i.url).is_some_and(|h| hosts.contains(&h)))
            .collect();
        let named = indexer_name.and_then(|n| all.iter().find(|i| i.name.eq_ignore_ascii_case(n)));
        let mut key = if let Some(i) = named.or_else(|| by_host.first().copied()) {
            Self::indexer(i)
        } else {
            let host = hosts.first().cloned().unwrap_or_else(|| "unknown".into());
            Self {
                key: crate::cache::md5_hex(&format!("unknown:{}", host)),
                name: format!("unlisted-{}", host),
                backoff: Vec::new(),
            }
        };
        for i in by_host {
            let b = format!("newznab:{}:{}/api", i.id, i.url.trim_end_matches('/'));
            if !key.backoff.contains(&b) {
                key.backoff.push(b);
            }
        }
        key
    }

    pub(crate) fn in_backoff(&self) -> bool {
        self.backoff
            .iter()
            .any(|k| crate::indexer::status::blocked(k))
    }
}

fn overrides(raw: &str) -> BTreeMap<String, u64> {
    let raw = raw.trim();
    if raw.starts_with('{') {
        return serde_json::from_str::<BTreeMap<String, u64>>(raw)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k.to_lowercase(), v))
            .collect();
    }
    raw.split(',')
        .filter_map(|p| {
            let (k, v) = p.rsplit_once('=')?;
            Some((k.trim().to_lowercase(), v.trim().parse().ok()?))
        })
        .collect()
}

struct Limits {
    default: u64,
    per: BTreeMap<String, u64>,
    pct: u64,
    api_per: BTreeMap<String, u64>,
    api_user_reserve: u64,
}

impl Limits {
    fn read(db: &Db) -> Self {
        let default = db
            .get_or_set_setting(
                "BACKGROUND_NZB_DAILY_LIMIT",
                "50",
                "Background NZB downloads per indexer per UTC day; 0 disables them",
            )
            .trim()
            .parse::<u64>()
            .unwrap_or(0);
        let per = overrides(&db.get_or_set_setting(
            "BACKGROUND_NZB_DAILY_LIMITS",
            "",
            "Per-indexer background limits, e.g. NZBGeek=50,NZBPlanet=20",
        ));
        let pct = db
            .get_or_set_setting(
                "BACKGROUND_INDEXER_LIMIT_PERCENT",
                "80",
                "Stop background NZB downloads at this percentage of reported indexer limits",
            )
            .trim()
            .parse::<u64>()
            .unwrap_or(80)
            .clamp(1, 100);
        let api_per = overrides(&db.get_or_set_setting(
            "INDEXER_API_DAILY_LIMITS",
            "",
            "Optional per-indexer API search limits per rolling 24h, e.g. NZBGeek=100,NZBPlanet=50",
        ));
        let api_user_reserve = db
            .get_or_set_setting(
                "INDEXER_API_USER_RESERVE",
                "5",
                "API searches per indexer kept exclusively for user requests",
            )
            .trim()
            .parse::<u64>()
            .unwrap_or(5);
        Self {
            default,
            per,
            pct,
            api_per,
            api_user_reserve,
        }
    }
    fn for_name(&self, name: &str) -> u64 {
        self.per
            .get(&name.to_lowercase())
            .copied()
            .unwrap_or(self.default)
    }
    fn api_for_name(&self, name: &str) -> Option<u64> {
        self.api_per.get(&name.to_lowercase()).copied()
    }
}

impl Db {
    fn budget_update<T>(
        &self,
        key: &BudgetKey,
        f: impl FnOnce(&mut Usage) -> Result<T, String>,
    ) -> Result<(T, Usage), String> {
        let conn = self.conn.lock().map_err(|_| "db lock".to_string())?;
        let mut u = load(&conn, key)?;
        let out = f(&mut u)?;
        save(&conn, key, &u)?;
        Ok((out, u))
    }

    /// Reserve one background download before contacting the indexer.
    pub(crate) fn reserve_background_nzb(&self, key: &BudgetKey) -> Result<(), String> {
        if key.in_backoff() {
            return Err("indexer is in backoff".into());
        }
        let limits = Limits::read(self);
        let limit = limits.for_name(&key.name);
        let result = self.budget_update(key, |u| {
            let (remaining, reason) = u.remaining(limit, limits.pct);
            if remaining == 0 {
                return Err(reason.unwrap_or("daily-budget").to_string());
            }
            u.background += 1;
            u.grabs_local += 1;
            u.grabs.increment();
            u.generic.increment();
            Ok(())
        });
        match result {
            Ok((_, u)) => {
                let (remaining, _) = u.remaining(limit, limits.pct);
                tracing::info!(
                    indexer = %key.name,
                    background_fetches = u.background,
                    daily_limit = limit,
                    remaining,
                    "[Indexer budget] background NZB fetch"
                );
                Ok(())
            }
            Err(reason) => {
                tracing::info!(
                    indexer = %key.name,
                    reason = %reason,
                    "[Indexer budget] skipping background NZB fetch"
                );
                Err(reason)
            }
        }
    }

    pub(crate) fn record_playback_nzb(&self, key: &BudgetKey) {
        let _ = self.budget_update(key, |u| {
            u.playback += 1;
            u.grabs_local += 1;
            u.grabs.increment();
            u.generic.increment();
            Ok(())
        });
    }

    /// Atomically reserve one indexer API search under the SQLite lock.
    /// Enforces configured per-indexer limits and reported indexer limits using a
    /// rolling 24-hour window when reset time is unknown, keeping the last
    /// `INDEXER_API_USER_RESERVE` searches for user requests.
    pub fn reserve_indexer_api(&self, key: &BudgetKey, kind: ApiRequestKind) -> Result<(), String> {
        self.reserve_indexer_api_at(key, kind, now_secs())
    }

    pub fn reserve_indexer_api_at(
        &self,
        key: &BudgetKey,
        kind: ApiRequestKind,
        now: i64,
    ) -> Result<(), String> {
        let limits = Limits::read(self);
        let configured_limit = limits.api_for_name(&key.name);
        let result = self.budget_update(key, |u| {
            u.prune_api_window(now);
            let (rem, reason) =
                u.api_remaining(now, configured_limit, limits.api_user_reserve, kind);
            if rem == Some(0) {
                return Err(reason.unwrap_or("indexer-api-limit").to_string());
            }
            u.api_timestamps.push(now);
            u.api_local += 1;
            u.api.increment();
            u.generic.increment();
            Ok(())
        });
        result.map(|_| ())
    }

    #[allow(dead_code)]
    pub(crate) fn record_indexer_api(&self, key: &BudgetKey) {
        let now = now_secs();
        let _ = self.budget_update(key, |u| {
            u.prune_api_window(now);
            u.api_timestamps.push(now);
            u.api_local += 1;
            u.api.increment();
            u.generic.increment();
            Ok(())
        });
    }

    pub(crate) fn record_indexer_limits(&self, key: &BudgetKey, reported: Reported) {
        if reported.is_empty() {
            return;
        }
        let _ = self.budget_update(key, |u| {
            let prev_api_cur = u.api.current;
            u.api.merge(&reported.api);
            // If the indexer's reported counter dropped, its quota window has reset.
            if let (Some(prev), Some(curr)) = (prev_api_cur, u.api.current) {
                if curr < prev {
                    u.api_timestamps.clear();
                    u.api_local = curr;
                }
            }
            u.grabs.merge(&reported.grabs);
            u.generic.merge(&reported.generic);
            Ok(())
        });
    }

    /// Safe summary: indexer names and counts only.
    pub fn indexer_budget_status(&self) -> Value {
        let limits = Limits::read(self);
        let mut keys: Vec<BudgetKey> = self
            .get_enabled_indexers()
            .iter()
            .map(BudgetKey::indexer)
            .collect();
        {
            if let Ok(conn) = self.conn.lock() {
                if ensure(&conn).is_ok() {
                    if let Ok(mut stmt) = conn.prepare("SELECT key, data FROM indexer_budget") {
                        if let Ok(rows) = stmt
                            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                        {
                            for (k, d) in rows.flatten() {
                                if let Ok(u) = serde_json::from_str::<Usage>(&d) {
                                    if u.day == today()
                                        && u.name.starts_with("unlisted-")
                                        && !keys.iter().any(|x| x.key == k)
                                    {
                                        keys.push(BudgetKey {
                                            key: k,
                                            name: u.name,
                                            backoff: Vec::new(),
                                        });
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        let mut out = Vec::new();
        if let Ok(conn) = self.conn.lock() {
            for k in keys {
                let Ok(u) = load(&conn, &k) else {
                    out.push(json!({"indexer":k.name,"remaining":0,"blocked":"storage-error"}));
                    continue;
                };
                let now = now_secs();
                let limit = limits.for_name(&k.name);
                let (mut remaining, mut blocked) = u.remaining(limit, limits.pct);
                if k.in_backoff() {
                    remaining = 0;
                    blocked = Some("backoff");
                }
                let api_cfg = limits.api_for_name(&k.name);
                let api_used = u.api.current.unwrap_or_else(|| u.rolling_api_used(now));
                let (api_rem, api_blocked) =
                    u.api_remaining(now, api_cfg, limits.api_user_reserve, ApiRequestKind::User);
                let effective_api_limit = match (api_cfg, u.api.max) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => u.generic.max,
                };
                out.push(json!({
                    "indexer": k.name,
                    "backgroundFetches": u.background,
                    "playbackFetches": u.playback,
                    "dailyLimit": limit,
                    "remaining": remaining,
                    "blocked": blocked,
                    "apiUsed": api_used,
                    "apiLimit": effective_api_limit,
                    "apiRemaining": api_rem,
                    "apiBlocked": api_blocked,
                    "apiWindow": "rolling-24h",
                    "reportedApi": u.api,
                    "reportedGrabs": u.grabs,
                    "reportedRateLimit": u.generic,
                }));
            }
        }
        json!({
            "reset": "00:00 UTC",
            "apiWindow": "rolling-24h",
            "apiUserReserve": limits.api_user_reserve,
            "reportedLimitPercent": limits.pct,
            "indexers": out,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_caps_and_ignores_search_page_and_release_counts() {
        let h = reqwest::header::HeaderMap::new();
        let caps =
            r#"<caps><limits max="100" default="50"/><apilimits apimax="20" grabmax="10"/></caps>"#;
        let r = parse_limits(&h, Some(caps));
        assert_eq!(r.api.max, Some(20));
        assert_eq!(r.grabs.max, Some(10));
        let none = parse_limits(
            &h,
            Some(
                r#"{"caps":{"limits":{"max":100}},"channel":{"item":[{"grabs":500,"apicurrent":9}]}}"#,
            ),
        );
        assert!(none.is_empty(), "{:?}", none);
    }

    #[test]
    fn new_utc_day_resets_usage_and_keeps_known_limits() {
        let mut u = Usage {
            day: 1,
            background: 50,
            ..Usage::default()
        };
        u.grabs = Quota {
            max: Some(100),
            current: Some(80),
            remaining: None,
        };
        assert_eq!(u.remaining(50, 80).0, 0);
        u.rollover(2);
        assert_eq!(u.background, 0);
        assert_eq!(u.grabs.max, Some(100));
        assert_eq!(u.grabs.current, None);
        assert_eq!(u.remaining(50, 80).0, 50);
    }
}
