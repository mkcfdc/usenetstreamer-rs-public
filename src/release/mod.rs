//! Release filename parser, episode parser, 4K-first resolution ranking, and Prism video card formatter.

mod format;
mod parser;

pub(crate) use format::regexes;
pub use format::{
    extract_guid_from_url, format_video_card, resolution_icon, resolution_label, resolution_rank,
    CardOptions,
};
pub(crate) use parser::detect_resolution;
pub use parser::{parse_release, parse_requested_id, ParsedRelease, RequestedEpisode};
