//! Stremio /:apiKey/stream/:type/:id.json handler.

mod handler;
mod hdr10;
pub(crate) use hdr10::dv_profile;
mod models;
mod search;

pub use handler::stream_handler;
use models::RankedCandidate;
use models::ReadyView;
pub use models::StoredStreamMeta;
use models::StreamBehaviorHints;
use models::StreamResponse;
use models::StremioStream;
use models::GIGABYTE;
use search::find_releases;
