//! Release filename parser, episode parser, device-aware compatibility ranking, and Prism video card formatter.

mod format;
mod parser;
mod ranking;

pub(crate) use format::regexes;
pub use format::{
    binge_group, extract_guid_from_url, format_video_card, resolution_icon, resolution_label,
    resolution_rank, CardOptions,
};
pub(crate) use parser::detect_resolution;
pub use parser::{parse_release, parse_requested_id, DiscKind, ParsedRelease, RequestedEpisode};
pub use ranking::{
    detect_device_profile, hdr_tier, ranking_table_json, resolution_rank_for_profile,
    score_release, DeviceProfile, HdrTier, ScoreInput, SCORE_DISC_BLURAY, SCORE_DISC_DVD,
};
