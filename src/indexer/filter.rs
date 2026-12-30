//! Normalize titles, match episodes, and deduplicate indexer results.

use regex::Regex;
use std::collections::HashMap;
use std::sync::OnceLock;

use super::*;

pub fn normalize_title(title: &str) -> String {
    static RE_BRACKETS: OnceLock<Regex> = OnceLock::new();
    static RE_NON_ALNUM: OnceLock<Regex> = OnceLock::new();
    static RE_KEYWORDS: OnceLock<Regex> = OnceLock::new();
    static RE_SPACES: OnceLock<Regex> = OnceLock::new();

    let s = title.to_ascii_lowercase();
    let s = RE_BRACKETS
        .get_or_init(|| Regex::new(r"[\[\](){}]").unwrap())
        .replace_all(&s, "");
    let s = RE_NON_ALNUM
        .get_or_init(|| Regex::new(r"[^a-z0-9]+").unwrap())
        .replace_all(&s, " ");
    let s = RE_KEYWORDS
        .get_or_init(|| {
            Regex::new(r"\b(repack|proper|internal|multi|dual|hdr|dv|atmos|subs|webrip|webdl|web-dl|bluray|uhd|remux|hevc|h265|x265|x264|avc|h264|10bit|2160p|1080p|720p|480p|576p|hdr10|dolby|vision)\b").unwrap()
        })
        .replace_all(&s, "");
    RE_SPACES
        .get_or_init(|| Regex::new(r"\s+").unwrap())
        .replace_all(&s, " ")
        .trim()
        .to_string()
}

pub fn file_matches_episode(title: &str, season: u32, episode: u32, allow_ep_word: bool) -> bool {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    type EpisodeRegexCache = HashMap<(u32, u32, bool), Regex>;
    static CACHE: OnceLock<Mutex<EpisodeRegexCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (season, episode, allow_ep_word);
    {
        let guard = cache.lock().expect("episode regex cache");
        if let Some(re) = guard.get(&key) {
            return re.is_match(title);
        }
    }
    let pat = if allow_ep_word {
        format!(
            r"(?i)(?:s0*{s}\.?e0*{e}|0*{s}x0*{e}|(?:episode|ep)\.?\s*0*{e})(?:[^0-9]|$)",
            s = season,
            e = episode
        )
    } else {
        format!(
            r"(?i)(?:s0*{s}\.?e0*{e}|0*{s}x0*{e})(?:[^0-9]|$)",
            s = season,
            e = episode
        )
    };
    let Ok(re) = Regex::new(&pat) else {
        return false;
    };
    let matched = re.is_match(title);
    let mut guard = cache.lock().expect("episode regex cache");
    // Bound memory if the server searches many different episodes.
    if guard.len() >= 256 && !guard.contains_key(&key) {
        guard.clear();
    }
    guard.insert(key, re);
    matched
}

pub(super) fn alphanumeric_lower(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn title_contains_name(title: &str, name: &str) -> bool {
    let norm_name = alphanumeric_lower(name);
    norm_name.is_empty() || alphanumeric_lower(title).contains(&norm_name)
}

pub(super) fn matches_options(
    item: &SearchResult,
    opts: &SearchOptions,
    allow_ep_word: bool,
    norm_name: &str,
) -> bool {
    if item.download_url.is_empty() || item.title.is_empty() {
        return false;
    }
    if let (Some(s), Some(e)) = (opts.season, opts.episode) {
        if !file_matches_episode(&item.title, s, e, allow_ep_word) {
            return false;
        }
    }
    if opts.name.is_some() && !norm_name.is_empty() {
        return alphanumeric_lower(&item.title).contains(norm_name);
    }
    true
}

/// Check whether any result matches without cloning or deduplicating the results.
pub(crate) fn has_matching_result(raw: &[SearchResult], opts: &SearchOptions) -> bool {
    let norm_name = opts
        .name
        .as_deref()
        .map(alphanumeric_lower)
        .unwrap_or_default();
    raw.iter()
        .any(|item| matches_options(item, opts, false, &norm_name))
}

pub fn filter_and_dedupe(
    raw: Vec<SearchResult>,
    opts: &SearchOptions,
    allow_ep_word: bool,
    prefer_guid_sort: bool,
) -> Vec<SearchResult> {
    let mut best: HashMap<String, SearchResult> = HashMap::with_capacity(raw.len());
    let norm_name = opts
        .name
        .as_deref()
        .map(alphanumeric_lower)
        .unwrap_or_default();
    for item in raw {
        if !matches_options(&item, opts, allow_ep_word, &norm_name) {
            continue;
        }
        let key = normalize_title(&item.title);
        match best.entry(key) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                if e.get().size < item.size {
                    e.insert(item);
                }
            }
            std::collections::hash_map::Entry::Vacant(e) => {
                e.insert(item);
            }
        }
    }
    let mut out: Vec<SearchResult> = best.into_values().collect();
    if prefer_guid_sort {
        out.sort_by(|a, b| {
            let ag = a.guid.as_deref().map(|g| !g.is_empty()).unwrap_or(false);
            let bg = b.guid.as_deref().map(|g| !g.is_empty()).unwrap_or(false);
            bg.cmp(&ag).then_with(|| b.size.cmp(&a.size))
        });
    } else {
        out.sort_by_key(|r| std::cmp::Reverse(r.size));
    }
    out
}
