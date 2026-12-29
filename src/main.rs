mod config;
mod error;
mod matcher;
mod mock;
mod server;
mod watcher;

use clap::Parser;
use config::AppConfig;
use error::Result;
use server::{AppState, create_router, load_mocks};
use std::path::PathBuf;
use std::process::ExitCode;
use tokio::sync::watch;
use tracing::{debug, error, info, warn};
use tracing_subscriber::EnvFilter;
use watcher::start_file_watcher;

/// A configurable HTTP mock server with YAML-defined responses.
#[derive(Debug, Parser)]
#[command(name = "jimjam", version, about)]
struct Cli {
    /// Path to the YAML configuration file.
    #[arg(short, long, default_value = "./config/config.yaml")]
    config: PathBuf,

    /// Override the server bind host.
    #[arg(long)]
    host: Option<String>,

    /// Override the server bind port.
    #[arg(short, long)]
    port: Option<u16>,

    /// Override the directory containing mock YAML files.
    #[arg(long)]
    mocks_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> ExitCode {
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("jimjam=info"));
    tracing_subscriber::fmt().with_env_filter(filter).init();

    if let Err(e) = run().await {
        error!(error = %e, "jimjam exited with error");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

async fn run() -> Result<()> {
    let cli = Cli::parse();

    info!("Starting jimjam mock server...");

    let mut config = AppConfig::load(&cli.config)?;
    if let Some(host) = cli.host {
        config.server.host = host;
    }
    if let Some(port) = cli.port {
        config.server.port = port;
    }
    if let Some(mocks_dir) = cli.mocks_dir {
        config.mock_files.directory = mocks_dir;
    }

    debug!(config_path = %cli.config.display(), "Configuration loaded successfully");
    info!(
        host = %config.server.host,
        port = config.server.port,
        mocks_dir = %config.mock_files.directory.display(),
        "Server configuration loaded"
    );

    let endpoints = load_mocks(&config)?;
    if endpoints.is_empty() {
        warn!("No mock endpoints were loaded");
    }

    let state = AppState::new(endpoints, config.clone());
    let (shutdown_tx, shutdown_rx) = watch::channel(false);

    let watcher_handle = if config.mock_files.hot_reload {
        match start_file_watcher(state.clone(), &config, shutdown_rx) {
            Ok(handle) => Some(handle),
            Err(e) => {
                warn!(error = %e, "Failed to start file watcher; hot reload disabled");
                None
            }
        }
    } else {
        None
    };

    let app = create_router(state);

    let addr = format!("{}:{}", config.server.host, config.server.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;

    info!(url = %format!("http://{addr}"), "jimjam is listening");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal(shutdown_tx))
        .await?;

    if let Some(handle) = watcher_handle {
        let _ = handle.await;
    }

    info!("jimjam shut down cleanly");
    Ok(())
}

async fn shutdown_signal(shutdown_tx: watch::Sender<bool>) {
    let ctrl_c = async {
        if let Err(e) = tokio::signal::ctrl_c().await {
            error!(error = %e, "Failed to install Ctrl+C handler");
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(e) => {
                error!(error = %e, "Failed to install SIGTERM handler");
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => info!("Received Ctrl+C, starting graceful shutdown"),
        () = terminate => info!("Received SIGTERM, starting graceful shutdown"),
    }

    let _ = shutdown_tx.send(true);
}
