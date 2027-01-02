//! Resolution labels, ranking, and formatted Stremio video cards.

use super::*;

pub(super) fn lowercase(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(s.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

pub fn resolution_label(resolution: &str) -> String {
    let r = lowercase(resolution);
    let pretty = if r.contains("4k") || r.contains("2160") {
        "2160P"
    } else if r.contains("1080") {
        "1080P"
    } else if r.contains("720") {
        "720P"
    } else if r.contains("480") {
        "480P"
    } else if r.contains("576") {
        "576P"
    } else if r == "unknown" {
        "Unknown"
    } else {
        resolution
    };
    pretty.to_string()
}

/// Stable auto-play group: `nzb-{resolution}-{dynamic range}`.
/// Depends only on the parsed release, never on the device profile or availability.
pub fn binge_group(parsed: &ParsedRelease) -> String {
    let r = lowercase(&parsed.resolution);
    let resolution = if r.contains("4k") || r.contains("2160") {
        "4K"
    } else if r.contains("1080") {
        "1080p"
    } else if r.contains("720") {
        "720p"
    } else if r.contains("576") {
        "576p"
    } else if r.contains("540") {
        "540p"
    } else if r.contains("480") {
        "480p"
    } else if r.contains("360") {
        "360p"
    } else {
        "Unknown"
    };
    let range = match (parsed.dolby_vision, parsed.hdr) {
        (true, false) => "DV",
        (true, true) => "DV-HDR10",
        (false, true) => "HDR10",
        (false, false) => "SDR",
    };
    format!("nzb-{}-{}", resolution, range)
}

pub fn resolution_rank(resolution: &str) -> u8 {
    let r = lowercase(resolution);
    if r.contains("4k") || r.contains("2160") || r.contains("uhd") {
        4
    } else if r.contains("2k") || r.contains("1440") {
        3
    } else if r.contains("1080") || r.contains("fhd") {
        2
    } else if r.contains("720") || r.contains("hd") {
        1
    } else {
        0
    }
}

pub fn resolution_icon(resolution: &str) -> &'static str {
    let r = lowercase(resolution);
    if r.contains("4k")
        || r.contains("2160")
        || r.contains("uhd")
        || r.contains("2k")
        || r.contains("1440")
    {
        "🔥 4K UHD"
    } else if r.contains("1080") || r.contains("fhd") {
        "🚀 FHD"
    } else if r.contains("720") {
        "💿 HD"
    } else {
        "💩 Unknown"
    }
}

pub struct CardOptions<'a> {
    pub size_gb: &'a str,
    pub source: &'a str,
    pub age_days: Option<i64>,
    pub grabs: Option<i64>,
    pub is_complete: Option<bool>,
}

pub fn format_video_card(parsed: &ParsedRelease, opts: &CardOptions<'_>) -> String {
    use std::fmt::Write;

    let mut out = String::with_capacity(parsed.title.len() + 160);
    let _ = write!(out, "🎬 {}", parsed.title);
    if let Some(y) = parsed.year.as_deref() {
        out.push_str(" (");
        out.push_str(y);
        out.push(')');
    }
    if let (true, Some(s), Some(e)) = (parsed.is_tv, parsed.season, parsed.episode) {
        let _ = write!(out, " S{:02}E{:02}", s, e);
    }

    fn part(out: &mut String, line_started: &mut bool, prefix: &str, value: &str) {
        out.push(if *line_started { ' ' } else { '\n' });
        *line_started = true;
        out.push_str(prefix);
        out.push_str(value);
    }

    let mut line = false;
    if let Some(ref src) = parsed.source {
        part(&mut out, &mut line, "🎥 ", src);
    }
    match (parsed.dolby_vision, parsed.hdr) {
        (true, true) => part(&mut out, &mut line, "", "DV HDR"),
        (true, false) => part(&mut out, &mut line, "", "DV"),
        (false, true) => part(&mut out, &mut line, "", "HDR"),
        (false, false) => {}
    }
    if let Some(ref vc) = parsed.video_codec {
        part(&mut out, &mut line, "🎞️ ", vc);
    }
    if parsed.is_disc() {
        part(&mut out, &mut line, "💿 ", "Disc image");
    }

    line = false;
    if let Some(ref ac) = parsed.audio_codec {
        part(&mut out, &mut line, "🎧 ", ac);
    }
    if let Some(ref ch) = parsed.audio_channels {
        part(&mut out, &mut line, "🔊 ", ch);
    }
    if !parsed.languages.is_empty() {
        part(&mut out, &mut line, "🗣️ ", "");
        for (i, lang) in parsed.languages.iter().enumerate() {
            if i > 0 {
                out.push_str(" / ");
            }
            out.push_str(lang);
        }
    }

    line = false;
    if let Some(a) = opts.age_days {
        part(&mut out, &mut line, "⏳ ", "");
        let _ = write!(out, "{} days old", a);
    }
    if let Some(g) = opts.grabs {
        part(&mut out, &mut line, "🤲 ", "");
        let _ = write!(out, "{} grabs", g);
    }
    if let Some(c) = opts.is_complete {
        part(
            &mut out,
            &mut line,
            "",
            if c { "✅ Complete" } else { "❌ Incomplete" },
        );
    }

    line = false;
    if !opts.size_gb.is_empty() {
        part(&mut out, &mut line, "📦 ", opts.size_gb);
        out.push_str(" GB");
    }
    if let Some(ref grp) = parsed.group {
        part(&mut out, &mut line, "🏷️ ", grp);
    }
    if !opts.source.is_empty() {
        part(&mut out, &mut line, "🔍 ", opts.source);
    }
    out
}

pub fn extract_guid_from_url(url_str: &str, is_hydra: bool) -> String {
    if is_hydra {
        return url_str.to_string();
    }
    if let Some(c) = regexes::RE_GUID.captures(url_str) {
        return c[1].to_string();
    }
    if let Some(c) = regexes::RE_LAST.captures(url_str) {
        return c[1].to_string();
    }
    url_str.to_string()
}

pub(crate) mod regexes {
    use regex::Regex;
    use std::sync::LazyLock;

    macro_rules! regexes {
    ($($name:ident = $pattern:expr;)*) => {
$(pub static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pattern).unwrap());)*
    };
}

    regexes! {
    RE_EP = r"(?i)\bS(\d{1,2})\.?E(\d{1,3})\b|\b(\d{1,2})x(\d{1,3})\b";
    RE_YEAR = r"\b((?:19|20)\d{2})\b";
    RE_SOURCE = r"(?i)\b(REMUX|BLURAY|BLU-RAY|BDRIP|BRRIP|WEB-DL|WEBDL|WEBRIP|HDTV|DVDRIP)\b";
    RE_VCODEC = r"(?i)\b(HEVC|H\.?265|X265|H\.?264|X264|AVC|AV1|VP9)\b";
    RE_ACODEC = r"(?i)\b(TRUEHD|ATMOS|DTS-HD\.?MA|DTS-HD|DTS|DDP|EAC3|E-AC-3|AC3|AC-3|AAC|FLAC|OPUS)(?:[0-9]\.[0-9])?\b|\b(DD\+)";
    RE_ACHAN = r"\b(7\.1|5\.1|2\.0|2\.1)\b";
    RE_DV = r"(?i)\b(DV|DoVi|Dolby[.\s_-]?Vision)\b";
    RE_CAM = r"(?i)\b(?:(?:H[DQ][.\s_-]*)?CAM(?:Rip|Rp)?|(?:HD[.\s_-]*)?TELE(?:SYNC|CINE)(?:Rip)?|HD[.\s_-]?T[CS]|T[CS][.\s_-](?:Rip|XviD|x264|x265|HEVC|H\.?264|H\.?265|AC3|AAC|MP3|LiNE|LINE|MD|LD)|Pre[.\s_-]?DVD(?:Rip)?|(?:DVD|BD|BR|HD)?[.\s_-]*Scr(?:eener)?|Workprint)\b";
    RE_BIT_DEPTH = r"(?i)\b(?:(8|10|12)[.\s_-]?bit|hi10p?|hevc[.\s_-]?10)\b";
    RE_HDR10 = r"(?i)\bHDR10\+?\b";
    RE_HDR = r"(?i)\b(HDR10\+|HDR10|HDR|HLG)\b";
    RE_GROUP = r"-([A-Za-z0-9]{2,16})(?:\.[a-z0-9]{2,4})?$";
    RE_CUT_EP = r"(?i)[.\s_-]S\d{1,2}\.?E\d{1,3}\b";
    RE_CUT_YEAR = r"(?i)[.\s_-](?:19|20)\d{2}\b";
    RE_CUT_RES = r"(?i)[.\s_-](?:2160p|1440p|1080p|720p|480p|4k)\b";
    RE_2160 = r"(?i)2160p|3840x2160|4096x2160|4k[-_. ](?:UHD|HEVC|BD|H\.?265)|(?:UHD|HEVC|BD|H\.?265)[-_. ]4k|COMPLETE.UHD|UHD.COMPLETE";
    RE_4K = r"(?i)\b4k\b";
    RE_1080 = r"(?i)(1080(i|p)|1920x1080|1440p|4kto1080p)(10bit)?";
    RE_FHD = r"(?i)\bFHD\b";
    RE_720 = r"(?i)(720(i|p)|1280x720|960p)(10bit)?";
    RE_576 = r"(?i)576(i|p)";
    RE_540 = r"(?i)540(i|p)";
    RE_480 = r"(?i)480(i|p)|640x480|848x480";
    RE_360 = r"(?i)360p";
    RE_DVD = r"(?i)\b(dvd(?:rip|scr|r)?|dvd9|dvd5|ntsc|pal)\b";
    RE_WEB = r"(?i)\b(web[-_. ]?dl|webrip|webdl)\b";
    RE_HDTV = r"(?i)\bhdtv\b";
    RE_XVID = r"(?i)\bxvid\b";
    RE_BDRIP = r"(?i)\b(bdrip|brrip)\b";
    RE_DISC_DVD = r"(?i)\b(?:VIDEO[._\s-]?TS|DVD[.\s_-]?R|MDVDR|DVD[59]|(?:COMPLETE|FULL)[.\s_-]+(?:(?:NTSC|PAL)[.\s_-]+)?DVD|DVD[.\s_-]?ISO)\b";
    RE_DISC_BD = r"(?i)\b(?:BDMV|BR[.\s_-]?DISK|BD[.\s_-]?ISO|BDISO|BD(?:25|50|66|100)|(?:COMPLETE|FULL)[.\s_-]+(?:UHD[.\s_-]+|M)?(?:BLU[.\s_-]?RAY|BD)|(?:UHD[.\s_-]+)?(?:BLU[.\s_-]?RAY|BD)[.\s_-]+ISO)\b";
    RE_DISC_IMG = r"(?i)(?:\.(?:iso|img|bin)\b|[.\s_\-\(\[]ISO(?:$|[.\s_\-\)\]]))";
    RE_TOK = r"[A-Za-z]+";
    RE_GUID = r"[?&]guid=([^&]+)";
    RE_LAST = r"/([^/?#]+)$";
    }
}

#[cfg(test)]
mod binge_group_tests {
    use crate::release::{binge_group, parse_release};

    #[test]
    fn separates_dynamic_ranges_and_normalizes_resolution() {
        let cases = [
            ("Show.S01E01.2160p.WEB-DL.DV.HEVC-GRP", "nzb-4K-DV"),
            (
                "Show.S01E01.2160p.WEB-DL.Dolby.Vision.HEVC-GRP",
                "nzb-4K-DV",
            ),
            (
                "Show.S01E01.2160p.WEB-DL.DoVi.HDR10.HEVC-GRP",
                "nzb-4K-DV-HDR10",
            ),
            (
                "Show.S01E01.2160p.WEB-DL.DV.HDR10+.HEVC-GRP",
                "nzb-4K-DV-HDR10",
            ),
            ("Show.S01E01.2160p.WEB-DL.HDR10.HEVC-GRP", "nzb-4K-HDR10"),
            ("Show.S01E01.2160p.WEB-DL.HDR10+.HEVC-GRP", "nzb-4K-HDR10"),
            ("Show.S01E01.2160p.WEB-DL.HDR.HEVC-GRP", "nzb-4K-HDR10"),
            ("Show.S01E01.2160p.WEB-DL.HLG.HEVC-GRP", "nzb-4K-HDR10"),
            ("Show.S01E01.2160p.WEB-DL.HEVC-GRP", "nzb-4K-SDR"),
            ("Show.S01E01.1080p.WEB-DL.H264-GRP", "nzb-1080p-SDR"),
            ("Show.S01E01.1080p.WEB-DL.DV.HEVC-GRP", "nzb-1080p-DV"),
            ("Show.S01E01.720p.WEB-DL.H264-GRP", "nzb-720p-SDR"),
            ("Show.S01E01.480p.WEB-DL.H264-GRP", "nzb-480p-SDR"),
            ("Show.S01E01.HEVC-GRP", "nzb-Unknown-SDR"),
        ];
        for (title, expected) in cases {
            assert_eq!(
                binge_group(&parse_release(title, true)),
                expected,
                "{title}"
            );
        }
        let mut alias = parse_release("Show.S01E01.2160p.WEB-DL.HDR10-GRP", true);
        alias.resolution = "2160P".into();
        assert_eq!(binge_group(&alias), "nzb-4K-HDR10");
    }

    #[test]
    fn stays_stable_across_episodes_and_release_groups() {
        let a = parse_release("Show.S01E01.2160p.WEB-DL.HDR10.HEVC-AAA", true);
        let b = parse_release("Show.S01E02.2160p.BluRay.HDR10.x265-BBB", true);
        let c = parse_release("Show.S01E02.2160p.WEB-DL.DV.HEVC-AAA", true);
        assert_eq!(binge_group(&a), binge_group(&b));
        assert_ne!(binge_group(&a), binge_group(&c));
    }
}
