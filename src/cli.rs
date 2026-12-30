//! CLI definition: `serve` (default) and `manage` subcommands for indexers.

use crate::db::Db;
use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "usenetstreamer-rs",
    about = "Rust port of UsenetStreamer Stremio add-on"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the HTTP server (default when no subcommand is given)
    Serve,
    /// Manage direct Newznab indexers in SQLite
    Manage {
        #[command(subcommand)]
        action: ManageAction,
    },
}

#[derive(Subcommand, Debug)]
pub enum ManageAction {
    /// List configured indexers (API keys are masked)
    List,
    /// Add a new Newznab indexer
    Add {
        name: String,
        url: String,
        api_key: String,
    },
    /// Remove an indexer by ID
    Remove { id: i64 },
    /// Enable an indexer by ID
    Enable { id: i64 },
    /// Disable an indexer by ID
    Disable { id: i64 },
}

pub fn run_manage(db: &Db, action: ManageAction) -> Result<(), String> {
    match action {
        ManageAction::List => {
            let list = db.get_all_indexers();
            if list.is_empty() {
                println!("No indexers configured.");
                return Ok(());
            }
            println!("{:<4} {:<20} {:<35} {:<8}", "ID", "Name", "URL", "Enabled");
            for idx in list {
                println!(
                    "{:<4} {:<20} {:<35} {:<8}",
                    idx.id,
                    idx.name,
                    idx.url,
                    if idx.enabled != 0 { "yes" } else { "no" }
                );
            }
            Ok(())
        }
        ManageAction::Add { name, url, api_key } => {
            let id = db.add_indexer(&name, &url, &api_key)?;
            println!("Added indexer #{} ({})", id, name);
            Ok(())
        }
        ManageAction::Remove { id } => {
            db.remove_indexer(id)?;
            println!("Removed indexer #{}", id);
            Ok(())
        }
        ManageAction::Enable { id } => {
            db.toggle_indexer(id, true)?;
            println!("Enabled indexer #{}", id);
            Ok(())
        }
        ManageAction::Disable { id } => {
            db.toggle_indexer(id, false)?;
            println!("Disabled indexer #{}", id);
            Ok(())
        }
    }
}
