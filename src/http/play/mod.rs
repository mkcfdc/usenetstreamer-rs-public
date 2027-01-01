//! Direct HTTP playback for private-mode streams through stremio-server-rs.

mod failures;
mod proxy;
mod sessions;

use failures::failed_key;
pub(in crate::http) use failures::failed_release_key;
use failures::failure;
use failures::playback_error;
use failures::record_midstream_failure;
use failures::upstream_failure;
use failures::PLAYBACK_START_TIMEOUT;
pub use proxy::play_handler;
use sessions::create_session;
use sessions::ensure_session;
use sessions::existing;
use sessions::proxy_request;
use sessions::sessions;
use sessions::setting;
use sessions::stream_url;
use sessions::valid_base;
pub use sessions::DEFAULT_SERVER_URL;

use failures::{CLIENT, RELEASE};
