//! Dynamic configuration manager (process env overrides SQLite settings).

use crate::db::Db;
use std::sync::Arc;

pub const SECRET_MASK: &str = "••••••••";

const DUMMY_NZBCHECK_KEYS: &[&str] = &[
    "SUPER_SECURE_KEY",
    "SUPER_SECURE_KEY_NO_ONE_KNOWS",
    "CHANGE_ME",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchProvider {
    Hydra,
    Prowlarr,
    Direct,
}

#[derive(Clone)]
pub struct Config {
    db: Arc<Db>,
}

impl Config {
    pub fn new(db: Arc<Db>) -> Self {
        Self { db }
    }

    pub fn cinemeta_url(&self) -> String {
        std::env::var("CINEMETA_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://v3-cinemeta.strem.io/meta".into())
    }

    pub fn tmdb_api_base(&self) -> String {
        std::env::var("TMDB_API_BASE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "https://api.themoviedb.org/3".into())
    }

    pub fn tmdb_api_key(&self) -> String {
        std::env::var("TMDB_API_KEY").unwrap_or_default()
    }

    pub fn addon_base_url(&self) -> String {
        self.db
            .get_or_set_setting("ADDON_BASE_URL", "", "Public URL for the addon")
            .trim()
            .trim_end_matches('/')
            .to_string()
    }

    pub fn addon_shared_secret(&self) -> String {
        self.db
            .get_or_set_setting("ADDON_SHARED_SECRET", "", "Secret for internal security")
    }

    pub fn addon_manifest_setting(&self, key: &str, default: &str) -> String {
        let value = self
            .db
            .get_or_set_setting(key, default, "Add-on manifest identity");
        if value.trim().is_empty() {
            default.to_string()
        } else {
            value.trim().to_string()
        }
    }

    pub fn port(&self) -> u16 {
        self.db
            .get_or_set_setting("PORT", "7000", "Port to listen on")
            .trim()
            .parse::<u16>()
            .unwrap_or(7000)
    }

    pub fn redis_url(&self) -> String {
        self.db.get_or_set_setting(
            "REDIS_URL",
            "redis://redis:6379",
            "Connection string for Redis",
        )
    }

    pub fn prowlarr_url(&self) -> String {
        self.db
            .get_or_set_setting("PROWLARR_URL", "", "URL for Prowlarr instance")
            .trim()
            .trim_end_matches('/')
            .to_string()
    }

    pub fn prowlarr_api_key(&self) -> String {
        self.db
            .get_or_set_setting("PROWLARR_API_KEY", "", "API Key for Prowlarr")
            .trim()
            .to_string()
    }

    pub fn nzbhydra_url(&self) -> String {
        self.db
            .get_or_set_setting("NZBHYDRA_URL", "", "URL for NZBHydra")
            .trim()
            .trim_end_matches('/')
            .to_string()
    }

    pub fn nzbhydra_api_key(&self) -> String {
        self.db
            .get_or_set_setting("NZBHYDRA_API_KEY", "", "API Key for NZBHydra")
            .trim()
            .to_string()
    }

    pub fn nzb_check_url(&self) -> String {
        self.db
            .get_or_set_setting(
                "NZB_CHECK_URL",
                "https://checknzb.filmwhisper.dev",
                "URL to the NZB Checking service",
            )
            .trim()
            .trim_end_matches('/')
            .to_string()
    }

    pub fn nzb_check_api_key(&self) -> String {
        self.db
            .get_or_set_setting("NZB_CHECK_API_KEY", "", "API key for the NZBCheck Service")
            .trim()
            .to_string()
    }

    pub fn indexing_method(&self) -> String {
        self.db.get_or_set_setting(
            "INDEXING_METHOD",
            "direct",
            "Selected indexing method (prowlarr, nzbhydra2, direct)",
        )
    }

    /// Default = false (Private mode: omit NNTP credentials from stream responses;
    /// stremio-server-rs uses its own server-side NNTP config).
    /// When true (opt-in Official-Server Compatibility mode), include standard Stremio
    /// `servers` URLs with credentials from SQLite `nntp_servers`.
    pub fn official_server_compat(&self) -> bool {
        self.db.get_or_set_setting(
            "OFFICIAL_SERVER_COMPAT",
            "false",
            "Opt-in: emit NNTP credentials in stream responses for official Stremio server (LAN only)",
        ) == "true"
    }

    /// Default = false (show disc releases labeled "Disc image" and ranked below normal releases).
    /// When true, hide full-disc releases (ISO, IMG, BDMV, VIDEO_TS, DVD5/DVD9, etc.).
    pub fn hide_disc_releases(&self) -> bool {
        self.db.get_or_set_setting(
            "HIDE_DISC_RELEASES",
            "false",
            "Hide full-disc releases (ISO/IMG/BDMV/VIDEO_TS) from stream results",
        ) == "true"
    }

    pub fn search_provider(&self) -> SearchProvider {
        if !self.nzbhydra_url().is_empty() && !self.nzbhydra_api_key().is_empty() {
            SearchProvider::Hydra
        } else if !self.prowlarr_url().is_empty() && !self.prowlarr_api_key().is_empty() {
            SearchProvider::Prowlarr
        } else {
            SearchProvider::Direct
        }
    }

    pub fn nzb_check_enabled(&self) -> bool {
        is_nzb_check_enabled(&self.nzb_check_url(), &self.nzb_check_api_key())
    }

    pub fn validate(&self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if self.addon_base_url().is_empty() {
            missing.push("ADDON_BASE_URL");
        }
        if self.addon_shared_secret().is_empty() {
            missing.push("ADDON_SHARED_SECRET");
        }
        missing
    }
}

pub fn is_nzb_check_key_usable(key: &str) -> bool {
    let k = key.trim();
    if k.is_empty() {
        return false;
    }
    if DUMMY_NZBCHECK_KEYS.contains(&k) {
        return false;
    }
    let lower = k.to_ascii_lowercase();
    if lower.starts_with("your-") || lower.starts_with("your_") {
        return false;
    }
    if lower.contains("placeholder") || lower.contains("changeme") || lower.contains("example") {
        return false;
    }
    true
}

pub fn is_nzb_check_enabled(url: &str, key: &str) -> bool {
    !url.trim().is_empty() && is_nzb_check_key_usable(key)
}

pub fn mask_secret(val: &str) -> String {
    if val.is_empty() {
        String::new()
    } else {
        SECRET_MASK.to_string()
    }
}

pub fn is_masked_or_unchanged(val: &str) -> bool {
    val == SECRET_MASK
}
