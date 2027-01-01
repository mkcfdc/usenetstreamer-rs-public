//! Parse Stremio identifiers, release filenames, resolutions, and languages.

use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RequestedEpisode {
    pub id: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

/// Parse Stremio stream id:
/// - movie: tt1234567 or tmdb:12345
/// - series: tt1234567:1:2 or tmdb:12345:1:2
pub fn parse_requested_id(media_type: &str, raw_id: &str) -> RequestedEpisode {
    let clean = raw_id.strip_suffix(".json").unwrap_or(raw_id);
    if media_type == "series" {
        let parts: Vec<&str> = clean.split(':').collect();
        if clean.starts_with("tmdb:") && parts.len() >= 4 {
            let base = format!("tmdb:{}", parts[1]);
            let s = parts[2].parse::<u32>().ok();
            let e = parts[3].parse::<u32>().ok();
            if s.is_some() && e.is_some() {
                return RequestedEpisode {
                    id: base,
                    season: s,
                    episode: e,
                };
            }
        } else if parts.len() >= 3 {
            let s = parts[1].parse::<u32>().ok();
            let e = parts[2].parse::<u32>().ok();
            if s.is_some() && e.is_some() {
                return RequestedEpisode {
                    id: parts[0].to_string(),
                    season: s,
                    episode: e,
                };
            }
        }
    }
    RequestedEpisode {
        id: clean.to_string(),
        season: None,
        episode: None,
    }
}

#[derive(Clone, Debug, Default)]
pub struct ParsedRelease {
    pub title: String,
    pub year: Option<String>,
    pub resolution: String,
    pub source: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub audio_codecs: Vec<String>,
    pub audio_channels: Option<String>,
    pub dolby_vision: bool,
    pub dv_profile: Option<u8>,
    pub hdr: bool,
    pub bit_depth: Option<u8>,
    pub is_cam: bool,
    pub group: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub is_tv: bool,
    pub languages: Vec<String>,
}

pub fn parse_release(raw_title: &str, is_series: bool) -> ParsedRelease {
    let res = detect_resolution(raw_title);

    let ep_cap = regexes::RE_EP.captures(raw_title);
    let (season, episode) = if let Some(c) = ep_cap {
        let s = c
            .get(1)
            .or_else(|| c.get(3))
            .and_then(|m| m.as_str().parse::<u32>().ok());
        let e = c
            .get(2)
            .or_else(|| c.get(4))
            .and_then(|m| m.as_str().parse::<u32>().ok());
        (s, e)
    } else {
        (None, None)
    };

    let year = regexes::RE_YEAR
        .captures(raw_title)
        .map(|c| c[1].to_string());

    let source = regexes::RE_SOURCE
        .captures(raw_title)
        .map(|c| c[1].to_ascii_uppercase());

    let video_codec = regexes::RE_VCODEC
        .captures(raw_title)
        .map(|c| c[1].to_ascii_uppercase());

    let mut audio_codecs: Vec<String> = Vec::new();
    for cap in regexes::RE_ACODEC.captures_iter(raw_title) {
        if let Some(m) = cap.get(1).or_else(|| cap.get(2)) {
            let norm = m.as_str().to_ascii_uppercase();
            if !audio_codecs.contains(&norm) {
                audio_codecs.push(norm);
            }
        }
    }
    let audio_codec = audio_codecs.first().cloned();

    let audio_channels = regexes::RE_ACHAN
        .captures(raw_title)
        .map(|c| c[1].to_string());

    let dolby_vision = regexes::RE_DV.is_match(raw_title);
    let hdr = regexes::RE_HDR.is_match(raw_title);
    let bit_depth = regexes::RE_BIT_DEPTH
        .captures(raw_title)
        .map(|c| {
            c.get(1)
                .and_then(|m| m.as_str().parse::<u8>().ok())
                .unwrap_or(10)
        })
        .or_else(|| regexes::RE_HDR10.is_match(raw_title).then_some(10));
    let is_cam = regexes::RE_CAM.is_match(raw_title);

    let group = regexes::RE_GROUP
        .captures(raw_title)
        .map(|c| c[1].to_string());

    let mut cut = raw_title.len();
    for re in [
        &*regexes::RE_CUT_EP,
        &*regexes::RE_CUT_YEAR,
        &*regexes::RE_CUT_RES,
    ] {
        if let Some(m) = re.find(raw_title) {
            if m.start() > 0 && m.start() < cut {
                cut = m.start();
            }
        }
    }
    let prefix = &raw_title[..cut];
    let mut title = String::with_capacity(prefix.len());
    for word in prefix
        .split(|c: char| c == '.' || c == '_' || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        if !title.is_empty() {
            title.push(' ');
        }
        title.push_str(word);
    }

    ParsedRelease {
        title: if title.is_empty() {
            raw_title.to_string()
        } else {
            title
        },
        year,
        resolution: res.to_string(),
        source,
        video_codec,
        audio_codec,
        audio_codecs,
        audio_channels,
        dolby_vision,
        dv_profile: crate::http::stream::dv_profile(raw_title),
        hdr,
        bit_depth,
        is_cam,
        group,
        season,
        episode,
        is_tv: is_series || (season.is_some() && episode.is_some()),
        languages: detect_languages(raw_title),
    }
}

/// Resolution grouping compatible with @ctrl/video-filename-parser as used by Deno.
/// Bare "UHD" is not 2160p. DVD / WEB-DL / HDTV / XviD without an explicit resolution fall back to 480p.
pub(crate) fn detect_resolution(title: &str) -> &'static str {
    if regexes::RE_2160.is_match(title) || regexes::RE_4K.is_match(title) {
        return "4K";
    }
    if regexes::RE_1080.is_match(title) || regexes::RE_FHD.is_match(title) {
        return "1080p";
    }
    if regexes::RE_720.is_match(title) {
        return "720p";
    }
    if regexes::RE_576.is_match(title) {
        return "576p";
    }
    if regexes::RE_540.is_match(title) {
        return "540p";
    }
    if regexes::RE_480.is_match(title) {
        return "480p";
    }
    if regexes::RE_360.is_match(title) {
        return "360p";
    }

    let dvd = regexes::RE_DVD.is_match(title);
    let web = regexes::RE_WEB.is_match(title);
    let hdtv = regexes::RE_HDTV.is_match(title);
    let xvid = regexes::RE_XVID.is_match(title);
    let bdrip = regexes::RE_BDRIP.is_match(title);
    if dvd || web || hdtv || xvid || bdrip {
        return "480p";
    }
    "Unknown"
}

pub(super) fn detect_languages(title: &str) -> Vec<String> {
    let rules: &[(&str, &[&str])] = &[
        ("English", &["english", "eng"]),
        ("Spanish", &["spanish", "spa", "castellano"]),
        ("French", &["french", "truefrench", "vostfr"]),
        ("German", &["german", "deutsch"]),
        ("Italian", &["italian", "ita"]),
        ("Japanese", &["japanese", "jpn"]),
        ("Korean", &["korean", "kor"]),
        ("Chinese", &["chinese"]),
        ("Hindi", &["hindi", "hin"]),
        ("Hebrew", &["hebrew", "hebsub", "hebdub"]),
        ("Russian", &["russian", "rus"]),
        ("Portuguese", &["portuguese"]),
        ("Dutch", &["dutch"]),
        ("Polish", &["polish"]),
        ("Swedish", &["swedish"]),
        ("Danish", &["danish"]),
        ("Norwegian", &["norwegian"]),
        ("Finnish", &["finnish"]),
        ("Turkish", &["turkish"]),
        ("Arabic", &["arabic"]),
        ("Czech", &["czech"]),
        ("Hungarian", &["hungarian"]),
        ("Greek", &["greek"]),
        ("Thai", &["thai"]),
        ("Ukrainian", &["ukrainian"]),
        ("Tamil", &["tamil"]),
        ("Telugu", &["telugu"]),
    ];
    let mut langs = Vec::new();
    let mut multi = false;
    let mut seen = 0u32;
    for tok in regexes::RE_TOK.find_iter(title) {
        let tok = tok.as_str();
        if tok.eq_ignore_ascii_case("multi") || tok.eq_ignore_ascii_case("dual") {
            multi = true;
        }
        for (i, (name, aliases)) in rules.iter().enumerate() {
            let bit = 1u32 << i;
            if seen & bit == 0 && aliases.iter().any(|a| a.eq_ignore_ascii_case(tok)) {
                seen |= bit;
                langs.push((*name).to_string());
            }
        }
    }
    if multi && !langs.iter().any(|l| l == "English") {
        langs.push("English".to_string());
    }
    if langs.is_empty() {
        langs.push("English".to_string());
    }
    langs
}
