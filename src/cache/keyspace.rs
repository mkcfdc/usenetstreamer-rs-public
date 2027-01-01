//! Shared Redis key names, expiration times, and opaque tokens.

use rand::RngCore;

pub const STREAM_TTL_SEC: u64 = 172_800; // 2 days
pub const RESOLVED_NZB_TTL_SEC: u64 = 21_600; // 6 hours
pub const NZB_TOKEN_TTL_SEC: u64 = 21_600; // 6 hours (short-lived opaque token)
pub const CINEMETA_TTL_SEC: u64 = 604_800; // 7 days
pub const SEARCH_TTL_SEC: u64 = 86_400; // 1 day
pub const NZBCHECK_TTL_SEC: u64 = 1_800; // 30 minutes
pub const PARTIAL_SEARCH_TTL_SEC: u64 = 1_800; // 30 minutes when a subset of indexers answered
pub const NZB_BODY_TTL_SEC: u64 = 21_600; // 6 hours
pub const AVAIL_OK_TTL_SEC: u64 = 21_600; // 6 hours
pub const AVAIL_MISSING_TTL_SEC: u64 = 86_400; // 24 hours

pub mod keys {
    pub fn stream(hash: &str) -> String {
        format!("streams:{}", hash)
    }
    pub fn stream_resolved(hash: &str) -> String {
        format!("streams:{}:resolved", hash)
    }
    pub fn nzb_token(token: &str) -> String {
        format!("nzb_token:{}", token)
    }
    pub fn cinemeta(media_type: &str, id: &str) -> String {
        format!("cinemeta:{}:{}", media_type, id)
    }
    pub fn search(id: &str, season: Option<u32>, episode: Option<u32>) -> String {
        match (season, episode) {
            // Identical keys to the Deno add-on: both services share cached searches.
            (Some(s), Some(e)) => format!("search:{}:{}:{}", id, s, e),
            _ => format!("search:{}", id),
        }
    }
    pub fn nzbcheck(indexer: &str, file_id: &str) -> String {
        format!("nzbcheck:{}:{}", indexer, file_id)
    }
    pub fn ready(hash: &str) -> String {
        format!("ready:{}", hash)
    }
    pub fn token_hash(token: &str) -> String {
        format!("nzb_token_hash:{}", token)
    }
    pub fn nzb_body(hash: &str) -> String {
        format!("usenet-rs:nzb_body:{}", hash)
    }
    pub fn availability(hash: &str) -> String {
        format!("usenet-rs:avail:{}", hash)
    }
    /// Set only after the streaming server actually delivered playable media.
    pub fn played(hash: &str) -> String {
        format!("usenet-rs:played:{}", hash)
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 15) as usize] as char);
    }
    out
}

pub fn generate_opaque_token() -> String {
    let mut buf = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut buf);
    hex(&buf)
}

pub fn md5_hex(input: &str) -> String {
    use md5::Digest;
    hex(&md5::Md5::digest(input.as_bytes()))
}
