//! Device-aware compatibility ranking and fixed scoring table.

use super::{resolution_rank, DiscKind, ParsedRelease};
use axum::http::HeaderMap;
use serde_json::{json, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceProfile {
    /// Default profile (TCL 4K TV, phone, general Stremio): 4K-first, deprioritize DV.
    Default,
    /// Private Roku channel profile (720p Sanyo TV): 720p/1080p first, prefer H.264 + AAC/AC3/EAC3, penalize DTS/TrueHD & DV.
    Roku,
}

impl DeviceProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceProfile::Default => "default",
            DeviceProfile::Roku => "roku",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrTier {
    /// SDR or HDR10/HDR10+/HLG without Dolby Vision.
    NonDv,
    /// Dolby Vision with an explicit HDR fallback tag (e.g. DV HDR / DV HDR10).
    DvWithHdr,
    /// Dolby Vision without an HDR fallback tag.
    DvOnly,
}

pub fn hdr_tier(parsed: &ParsedRelease) -> HdrTier {
    match (parsed.dolby_vision, parsed.hdr) {
        (false, _) => HdrTier::NonDv,
        (true, true) => HdrTier::DvWithHdr,
        (true, false) => HdrTier::DvOnly,
    }
}

/// Detect the client device profile from query parameters or request headers.
/// Only used for stream ordering preferences, never for authorization.
pub fn detect_device_profile(query: Option<&str>, headers: &HeaderMap) -> DeviceProfile {
    if let Some(q) = query {
        for pair in q.split('&') {
            let Some((k, v)) = pair.split_once('=') else {
                continue;
            };
            if (k.eq_ignore_ascii_case("device") || k.eq_ignore_ascii_case("profile"))
                && v.eq_ignore_ascii_case("roku")
            {
                return DeviceProfile::Roku;
            }
        }
    }

    for hdr in ["x-device-profile", "x-stremio-device"] {
        if let Some(val) = headers.get(hdr).and_then(|v| v.to_str().ok()) {
            if val.trim().eq_ignore_ascii_case("roku") {
                return DeviceProfile::Roku;
            }
        }
    }

    if let Some(ua) = headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
    {
        if ua.to_ascii_lowercase().contains("roku-stremio") {
            return DeviceProfile::Roku;
        }
    }

    DeviceProfile::Default
}

/// Resolution group ordering per device profile (higher = shown and checked first).
pub fn resolution_rank_for_profile(profile: DeviceProfile, resolution: &str) -> u8 {
    match profile {
        DeviceProfile::Default => resolution_rank(resolution),
        DeviceProfile::Roku => {
            let r = resolution.to_ascii_lowercase();
            if r.contains("720") {
                6
            } else if r.contains("1080") || r.contains("fhd") {
                5
            } else if r.contains("576")
                || r.contains("540")
                || r.contains("480")
                || r.contains("360")
            {
                4
            } else if r == "unknown" || r.is_empty() {
                3
            } else if r.contains("2k") || r.contains("1440") {
                2
            } else if r.contains("4k") || r.contains("2160") || r.contains("uhd") {
                1
            } else {
                3
            }
        }
    }
}

pub struct ScoreInput<'a> {
    pub parsed: &'a ParsedRelease,
    pub verified: bool,
    pub pending_failure: bool,
}

// Fixed scoring table constants (shared with /configure display).
pub const SCORE_VERIFIED: i32 = 150;
pub const SCORE_NON_DV: i32 = 0;
pub const SCORE_DV_WITH_HDR: i32 = -300;
pub const SCORE_DV_ONLY: i32 = -1000;
pub const SCORE_DISC_BLURAY: i32 = -1200;
pub const SCORE_DISC_DVD: i32 = -1800;
pub const SCORE_CAM: i32 = -2000;
pub const SCORE_PENDING_FAILURE: i32 = -5000;

pub const SCORE_ROKU_H264_8BIT: i32 = 100;
pub const SCORE_ROKU_H264_10BIT: i32 = -400;
pub const SCORE_ROKU_HEVC: i32 = 20;
pub const SCORE_ROKU_AV1_VP9: i32 = -300;
pub const SCORE_ROKU_AUDIO_COMPAT: i32 = 80;
pub const SCORE_ROKU_AUDIO_INCOMPAT_ONLY: i32 = -600;

fn source_bonus(source: Option<&str>) -> i32 {
    match source {
        Some("REMUX") => 20,
        Some("BLURAY" | "BLU-RAY") => 15,
        Some("WEB-DL" | "WEBDL") => 10,
        Some("WEBRIP") => 5,
        _ => 0,
    }
}

fn is_roku_compat_audio(codec: &str) -> bool {
    matches!(
        codec,
        "AAC" | "AC3" | "AC-3" | "EAC3" | "E-AC-3" | "DDP" | "DD+"
    )
}

fn is_roku_incompat_audio(codec: &str) -> bool {
    matches!(
        codec,
        "DTS" | "DTS-HD" | "DTS-HD.MA" | "DTS-HDMA" | "TRUEHD" | "ATMOS"
    )
}

/// Compute a deterministic compatibility score for ranking within a resolution group.
/// Higher scores appear first and receive background availability checks and prewarm first.
pub fn score_release(profile: DeviceProfile, input: &ScoreInput<'_>) -> i32 {
    let p = input.parsed;
    let mut score = 0i32;

    score += match hdr_tier(p) {
        HdrTier::NonDv => SCORE_NON_DV,
        HdrTier::DvWithHdr => SCORE_DV_WITH_HDR,
        HdrTier::DvOnly => SCORE_DV_ONLY,
    };

    if input.verified {
        score += SCORE_VERIFIED;
    }

    match p.disc_kind {
        Some(DiscKind::Dvd) => score += SCORE_DISC_DVD,
        Some(DiscKind::BluRay | DiscKind::Image) => score += SCORE_DISC_BLURAY,
        None => {}
    }

    if p.is_cam {
        score += SCORE_CAM;
    }

    if input.pending_failure {
        score += SCORE_PENDING_FAILURE;
    }

    score += source_bonus(p.source.as_deref());

    if profile == DeviceProfile::Roku {
        if let Some(vc) = p.video_codec.as_deref() {
            let v = vc.to_ascii_uppercase();
            if v.contains("264") || v == "AVC" {
                if p.bit_depth == Some(10) {
                    score += SCORE_ROKU_H264_10BIT;
                } else {
                    score += SCORE_ROKU_H264_8BIT;
                }
            } else if v.contains("265") || v == "HEVC" {
                score += SCORE_ROKU_HEVC;
            } else if v == "AV1" || v == "VP9" {
                score += SCORE_ROKU_AV1_VP9;
            }
        }

        if !p.audio_codecs.is_empty() {
            let has_compat = p.audio_codecs.iter().any(|c| is_roku_compat_audio(c));
            let has_incompat = p.audio_codecs.iter().any(|c| is_roku_incompat_audio(c));
            if has_compat && !has_incompat {
                score += SCORE_ROKU_AUDIO_COMPAT;
            } else if has_incompat && !has_compat {
                score += SCORE_ROKU_AUDIO_INCOMPAT_ONLY;
            }
            // If both compatible and incompatible tracks are listed (e.g. TrueHD + AC3), neutral (0).
        }
    }

    score
}

/// Machine-readable summary of the fixed scoring table for /api/config and /configure.
pub fn ranking_table_json() -> Value {
    json!({
        "profiles": {
            "default": {
                "resolutionOrder": ["4K", "2K", "1080p", "720p", "480p/576p", "Unknown"],
                "description": "Default (TCL 4K TV / phone / general Stremio): 4K-first, non-DV before DV+HDR before DV-only."
            },
            "roku": {
                "trigger": "Query ?device=roku or header X-Device-Profile: roku / User-Agent: Roku-Stremio",
                "resolutionOrder": ["720p", "1080p", "480p/576p", "Unknown", "2K", "4K"],
                "description": "Roku (720p Sanyo TV): 720p/1080p first, prefers H.264 8-bit + AAC/AC3/EAC3, penalizes DTS/TrueHD, H.264 10-bit, AV1/VP9, and DV."
            }
        },
        "weights": [
            { "rule": "Verified playable (⚡)", "score": SCORE_VERIFIED, "profiles": "all" },
            { "rule": "Non-DV (SDR / HDR10 / HDR10+ / HLG)", "score": SCORE_NON_DV, "profiles": "all" },
            { "rule": "Dolby Vision with HDR fallback (DV HDR)", "score": SCORE_DV_WITH_HDR, "profiles": "all" },
            { "rule": "Dolby Vision only (no HDR fallback)", "score": SCORE_DV_ONLY, "profiles": "all" },
            { "rule": "Disc image (Blu-ray / ISO / IMG)", "score": SCORE_DISC_BLURAY, "profiles": "all" },
            { "rule": "Disc image (DVD — transcode required)", "score": SCORE_DISC_DVD, "profiles": "all" },
            { "rule": "CAM / TeleSync / TeleCine / Screener", "score": SCORE_CAM, "profiles": "all" },
            { "rule": "Previously failed (pending recheck)", "score": SCORE_PENDING_FAILURE, "profiles": "all" },
            { "rule": "Source bonus (REMUX / BluRay / WEB-DL / WEBRip)", "score": "+20 / +15 / +10 / +5", "profiles": "all" },
            { "rule": "H.264 / AVC (8-bit)", "score": SCORE_ROKU_H264_8BIT, "profiles": "roku" },
            { "rule": "H.264 10-bit", "score": SCORE_ROKU_H264_10BIT, "profiles": "roku" },
            { "rule": "HEVC / H.265", "score": SCORE_ROKU_HEVC, "profiles": "roku" },
            { "rule": "AV1 / VP9", "score": SCORE_ROKU_AV1_VP9, "profiles": "roku" },
            { "rule": "Compatible audio (AAC / AC3 / EAC3 / DDP)", "score": SCORE_ROKU_AUDIO_COMPAT, "profiles": "roku" },
            { "rule": "DTS / TrueHD / Atmos only", "score": SCORE_ROKU_AUDIO_INCOMPAT_ONLY, "profiles": "roku" }
        ]
    })
}
