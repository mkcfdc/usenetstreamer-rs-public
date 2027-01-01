//! Alternate HLS stream entries that remove Dolby Vision from a compatible base layer.

use super::*;
use crate::release::{binge_group, DeviceProfile, ParsedRelease};
use regex::Regex;
use std::sync::LazyLock;

pub(crate) const DEFAULT_HDR10_SERVER_URL: &str = "http://192.168.0.207:11470";

static EXPLICIT_PROFILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^a-z0-9])(?:(?:DV|DoVi|Dolby[.\s_-]?Vision)[.\s_-]*(?:profile|prof|p)[.\s_-]*0?(5|7|8|9|10)|(?:DV|DoVi)(5|7|8|10)|(?:dvhe|dvh1|dvav|dva1|dav1)[.](0?5|0?7|0?8|10))(?:$|[^0-9a-z])",
    )
    .unwrap()
});
static BARE_PROFILE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^a-z0-9])(?:DV|DoVi|Dolby[.\s_-]?Vision)[.\s_-]+(5|7|8|10)").unwrap()
});

/// Dolby Vision profile named in a release, if present.
/// Audio channel notation such as DV.5.1 is not treated as a DV profile.
pub(crate) fn dv_profile(text: &str) -> Option<u8> {
    if let Some(c) = EXPLICIT_PROFILE.captures(text) {
        return (1..=3)
            .filter_map(|i| c.get(i))
            .find_map(|m| m.as_str().parse().ok());
    }
    for c in BARE_PROFILE.captures_iter(text) {
        let Ok(profile) = c[1].parse::<u8>() else {
            continue;
        };
        let suffix = &text[c.get(1).unwrap().end()..];
        let mut chars = suffix.chars();
        match chars.next() {
            Some(ch) if ch.is_ascii_alphanumeric() => continue,
            Some('.') => {
                if let Some(d) = chars.next().filter(|ch| ch.is_ascii_digit()) {
                    if profile != 8 || !matches!(d, '1' | '2' | '4') {
                        continue;
                    }
                }
            }
            _ => {}
        }
        return Some(profile);
    }
    None
}

fn valid_base(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let u = url::Url::parse(trimmed).ok()?;
    (matches!(u.scheme(), "http" | "https")
        && u.host_str().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none())
    .then(|| trimmed.to_string())
}

/// Streaming server address reachable by the TV.
pub(super) fn server_url(state: &crate::AppState) -> Option<String> {
    let raw = state.db.get_or_set_setting(
        "HDR10_SERVER_URL",
        "",
        "Streaming server address for HDR10 alternate streams",
    );
    resolve_server(&raw)
}

fn resolve_server(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("off") {
        None
    } else if raw.is_empty() {
        Some(DEFAULT_HDR10_SERVER_URL.to_string())
    } else {
        valid_base(raw)
    }
}

/// Add an HDR10 remux entry immediately after a Dolby Vision release.
/// Reuses the source release's short-lived opaque playback token; never encodes indexer URLs.
pub(super) fn extra_stream_variants(
    parsed: &ParsedRelease,
    primary: &StremioStream,
    token: &str,
    media_base: &str,
    profile: DeviceProfile,
    server: Option<&str>,
) -> Vec<StremioStream> {
    let filename = primary.behavior_hints.filename.as_deref().unwrap_or("");
    let title_profile = parsed.dv_profile;
    let file_profile = dv_profile(filename);
    let dv = parsed.dolby_vision || title_profile.is_some();
    if profile == DeviceProfile::Roku
        || !dv
        || title_profile == Some(5)
        || file_profile == Some(5)
        || token.is_empty()
    {
        return Vec::new();
    }
    let (Some(server), Some(media_base)) = (server.and_then(valid_base), valid_base(media_base))
    else {
        return Vec::new();
    };

    let media_url = format!("{}/play/{}", media_base, token);
    let encoded =
        percent_encoding::utf8_percent_encode(&media_url, percent_encoding::NON_ALPHANUMERIC);

    // Separate job from any job playing the original stream.
    let job = if token.len() <= 58
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        format!("hdr10-{}", token)
    } else {
        format!("hdr10-{}", crate::cache::md5_hex(token))
    };
    let url = format!(
        "{}/hlsv2/{}/master.m3u8?mediaURL={}&stripDoVi=1&videoCodecs=h264&videoCodecs=hevc&audioCodecs=aac&audioCodecs=ac3&audioCodecs=eac3&maxAudioChannels=6&maxWidth=3840&allow10bit=1&allowHdr=1",
        server, job, encoded
    );

    let mut hdr = parsed.clone();
    hdr.dolby_vision = false;
    hdr.hdr = true;

    vec![StremioStream {
        name: format!("{}\nHDR10 (DV removed)", primary.name),
        description: format!("HDR10 (DV removed)\n{}", primary.description),
        url: Some(url),
        nzb_url: None,
        servers: None,
        size: primary.size,
        behavior_hints: StreamBehaviorHints {
            binge_group: binge_group(&hdr),
            not_web_ready: true,
            filename: primary.behavior_hints.filename.clone(),
            video_size: primary.behavior_hints.video_size,
        },
    }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::release::parse_release;

    fn primary(parsed: &ParsedRelease, filename: &str, verified: bool) -> StremioStream {
        StremioStream {
            name: format!("{}2160P", if verified { "⚡ " } else { "" }),
            description: "Original release details".into(),
            url: Some("http://192.168.0.207:7001/play/abcdef0123456789".into()),
            nzb_url: None,
            servers: None,
            size: 1234,
            behavior_hints: StreamBehaviorHints {
                binge_group: binge_group(parsed),
                not_web_ready: true,
                filename: Some(filename.into()),
                video_size: Some(1234),
            },
        }
    }

    fn variants(title: &str, device: DeviceProfile, verified: bool) -> Vec<StremioStream> {
        let p = parse_release(title, false);
        let s = primary(&p, title, verified);
        let out = extra_stream_variants(
            &p,
            &s,
            "abcdef0123456789",
            "http://192.168.0.207:7001",
            device,
            resolve_server("").as_deref(),
        );
        for v in &out {
            assert_eq!(v.name.contains('⚡'), s.name.contains('⚡'));
        }
        out
    }

    #[test]
    fn creates_hdr10_entry_for_dv_only_and_dv_with_hdr() {
        for title in [
            "Movie.2024.2160p.WEB-DL.DV.HEVC-GRP",
            "Movie.2024.2160p.WEB-DL.DV.HDR10.HEVC-GRP",
            "Movie.2024.2160p.BluRay.DV.P7.HEVC-GRP",
            "Movie.2024.2160p.BluRay.DoVi.P8.1.HEVC-GRP",
            "Movie.2024.2160p.WEB-DL.DV.DDP5.1.HEVC-GRP",
            "Movie.2024.2160p.WEB-DL.DV.5.1.HEVC-GRP",
        ] {
            for verified in [false, true] {
                let out = variants(title, DeviceProfile::Default, verified);
                assert_eq!(out.len(), 1, "{title}");
                let v = &out[0];
                assert!(v.name.contains("HDR10 (DV removed)"));
                assert!(v.description.starts_with("HDR10 (DV removed)\n"));
                assert_eq!(v.behavior_hints.binge_group, "nzb-4K-HDR10");
                let u = url::Url::parse(v.url.as_deref().unwrap()).unwrap();
                assert_eq!(u.host_str(), Some("192.168.0.207"));
                assert_eq!(u.port(), Some(11470));
                assert_eq!(u.path(), "/hlsv2/hdr10-abcdef0123456789/master.m3u8");
                let q: Vec<_> = u
                    .query_pairs()
                    .map(|(k, v)| (k.into_owned(), v.into_owned()))
                    .collect();
                assert!(q.contains(&(
                    "mediaURL".into(),
                    "http://192.168.0.207:7001/play/abcdef0123456789".into()
                )));
                assert!(q.contains(&("stripDoVi".into(), "1".into())));
                assert!(!q.iter().any(|(k, _)| k == "forceVideoTranscode"));
            }
        }
    }

    #[test]
    fn skips_non_dv_profile_5_and_roku() {
        for title in [
            "Movie.2024.2160p.HDR10.HEVC-GRP",
            "Movie.2024.1080p.WEB-DL.H264-GRP",
            "Movie.2024.2160p.DV.P5.HEVC-GRP",
            "Movie.2024.2160p.DV5.HEVC-GRP",
            "Movie.2024.2160p.DVP5.HEVC-GRP",
            "Movie.2024.2160p.Dolby.Vision.Profile.5.HEVC-GRP",
            "Movie.2024.2160p.DV.5.HEVC-GRP",
            "Movie.2024.2160p.dvhe.05.06.HEVC-GRP",
        ] {
            assert!(
                variants(title, DeviceProfile::Default, true).is_empty(),
                "{title}"
            );
        }
        assert!(variants(
            "Movie.2024.2160p.DV.HDR10.HEVC-GRP",
            DeviceProfile::Roku,
            true
        )
        .is_empty());

        let p = parse_release("Movie.2024.2160p.DV.HEVC-GRP", false);
        let s = primary(&p, "Movie.2024.2160p.DV.P5.mkv", false);
        assert!(extra_stream_variants(
            &p,
            &s,
            "abc",
            "http://192.168.0.207:7001",
            DeviceProfile::Default,
            Some(DEFAULT_HDR10_SERVER_URL)
        )
        .is_empty());
    }

    #[test]
    fn uses_configured_server_and_requires_full_http_urls() {
        let title = "Show.S01E01.1080p.WEB-DL.DV.HEVC-GRP";
        let p = parse_release(title, true);
        let s = primary(&p, title, false);
        let server = resolve_server("http://192.168.0.50:11470/");
        let out = extra_stream_variants(
            &p,
            &s,
            "abc",
            "https://addon.lan",
            DeviceProfile::Default,
            server.as_deref(),
        );
        assert!(out[0]
            .url
            .as_ref()
            .unwrap()
            .starts_with("http://192.168.0.50:11470/hlsv2/hdr10-abc/master.m3u8?"));
        let u = url::Url::parse(out[0].url.as_ref().unwrap()).unwrap();
        assert_eq!(
            u.query_pairs().find(|(k, _)| k == "mediaURL").unwrap().1,
            "https://addon.lan/play/abc"
        );
        assert_eq!(out[0].behavior_hints.binge_group, "nzb-1080p-HDR10");

        for bad_base in ["", "/play", "file:///tmp", "http://user:pass@addon.lan"] {
            assert!(extra_stream_variants(
                &p,
                &s,
                "abc",
                bad_base,
                DeviceProfile::Default,
                server.as_deref()
            )
            .is_empty());
        }
        assert!(resolve_server("off").is_none());
        assert!(resolve_server("not a url").is_none());

        let long = "a".repeat(100);
        let out = extra_stream_variants(
            &p,
            &s,
            &long,
            "http://addon.lan",
            DeviceProfile::Default,
            server.as_deref(),
        );
        let u = url::Url::parse(out[0].url.as_ref().unwrap()).unwrap();
        assert!(u.path().split('/').nth(2).unwrap().len() <= 64);
    }

    #[test]
    fn parses_dv_profiles() {
        assert_eq!(dv_profile("Movie.DV.P5.mkv"), Some(5));
        assert_eq!(dv_profile("Movie.DV.8.1.HDR10.mkv"), Some(8));
        assert_eq!(dv_profile("Movie.DV7.mkv"), Some(7));
        assert_eq!(dv_profile("Movie.DV.HDR10.mkv"), None);
        assert_eq!(dv_profile("Movie.DV.5.1.mkv"), None);
        assert_eq!(dv_profile("Movie.DV.7.1.mkv"), None);
    }
}
