use clap::Parser;
use std::net::SocketAddr;
use std::sync::Arc;
use tracing_subscriber::EnvFilter;
use usenetstreamer_rs::cli::{run_manage, Cli, Command};
use usenetstreamer_rs::db::Db;
use usenetstreamer_rs::http::build_router;
use usenetstreamer_rs::AppState;

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let db_path = std::env::var("DB_PATH").unwrap_or_else(|_| "nzb_indexers.db".to_string());
    let db =
        Arc::new(Db::open(std::path::Path::new(&db_path)).expect("Failed to open SQLite database"));

    match cli.command.unwrap_or(Command::Serve) {
        Command::Manage { action } => {
            if let Err(e) = run_manage(&db, action) {
                eprintln!("Error: {}", e);
                std::process::exit(1);
            }
        }
        Command::Serve => {
            let backoff_path = std::path::Path::new(&db_path)
                .parent()
                .unwrap_or_else(|| std::path::Path::new(""))
                .join("indexer-backoff.json");
            usenetstreamer_rs::indexer::status::init_persistence(backoff_path);
            let state = Arc::new(AppState::new(db));
            let port = state.cfg.port();
            let addr: SocketAddr = ([0, 0, 0, 0], port).into();
            let app = build_router(state.clone());

            let mode = if state.cfg.official_server_compat() {
                "OFFICIAL_SERVER_COMPAT (WARNING: NNTP credentials emitted in streams)"
            } else {
                "PRIVATE (no credentials or indexer API keys in stream responses)"
            };
            tracing::info!("usenetstreamer-rs listening on http://{} [{}]", addr, mode);

            let listener = tokio::net::TcpListener::bind(addr)
                .await
                .expect("Failed to bind TCP port");

            let cache_dir = std::path::Path::new(&db_path)
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| std::path::Path::new("."))
                .to_path_buf();
            usenetstreamer_rs::tls::spawn(state.clone(), app.clone(), cache_dir);

            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .with_graceful_shutdown(shutdown_signal())
            .await
            .expect("HTTP server error");
        }
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
    tracing::info!("Shutdown signal received, draining...");
}
