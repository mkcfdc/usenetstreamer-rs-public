//! Direct Newznab indexer search (parallel across all enabled SQLite indexers).

mod aggregate;
mod client;
mod xml;

pub use aggregate::search_direct;
use client::fetch_remote;
use client::MOVIE_CATEGORIES;
use client::TV_CATEGORIES;
use xml::parse_newznab_xml;
use xml::safe_code;
use xml::safe_error;
use xml::xml_error;

pub(crate) use self::xml::xml_error as budget_xml_error;
