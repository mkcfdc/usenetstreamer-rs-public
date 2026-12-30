//! LAN-only Config UI and Admin API.
//! Stored credentials are masked, except for the add-on install links on the LAN-only /configure page.

mod indexers;
mod nntp;
mod settings;
mod ui;

pub use indexers::{
    create_indexer, delete_indexer, list_indexers, test_indexer, toggle_indexer, CreateIndexerReq,
    TestIndexerReq, ToggleReq,
};
pub use nntp::{api_health, create_nntp, delete_nntp, list_nntp, toggle_nntp};
pub use settings::{get_config, put_config};
pub use ui::configure_page;
pub(crate) use ui::is_lan_ip;
pub(crate) use ui::valid_host;
use ui::CONFIG_KEYS;
