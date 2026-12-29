use crate::config::AppConfig;
use crate::error::Result;
use crate::server::AppState;
use notify::RecursiveMode;
use notify_debouncer_mini::{DebouncedEventBatch, DebouncedEventKind, new_debouncer};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{error, info, warn};

/// Start a background file watcher that hot-reloads mock files on YAML changes or OS rescans.
pub fn start_file_watcher(
    state: AppState,
    config: &AppConfig,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Result<JoinHandle<()>> {
    let mock_dir = config.mock_files.directory.canonicalize()?;

    let (tx, mut rx) = mpsc::channel(100);

    // Create debounced watcher (waits 500ms after last change)
    let mut debouncer = new_debouncer(Duration::from_millis(500), move |res| {
        if let Err(err) = tx.try_send(res) {
            warn!(error = %err, "Dropping file watcher event because reload channel is full or closed");
        }
    })?;

    debouncer
        .watcher()
        .watch(&mock_dir, RecursiveMode::Recursive)?;

    info!(dir = %mock_dir.display(), "Watching for mock file changes");

    // Keep watcher alive and handle events until shutdown
    let handle = tokio::spawn(async move {
        let _debouncer = debouncer; // Keep ownership to prevent drop

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    info!("Stopping file watcher");
                    break;
                }
                maybe_result = rx.recv() => {
                    let Some(result) = maybe_result else {
                        break;
                    };
                    match result {
                        Ok(DebouncedEventBatch::Events(events)) => {
                            let has_yaml_changes = events.iter().any(|e| {
                                e.path
                                    .extension()
                                    .is_some_and(|ext| ext == "yaml" || ext == "yml")
                                    && matches!(e.kind, DebouncedEventKind::Any)
                            });

                            if has_yaml_changes {
                                info!("Mock files changed, reloading...");
                                if let Err(e) = state.reload_mocks().await {
                                    error!(error = %e, "Failed to reload mocks");
                                }
                            }
                        }
                        Ok(DebouncedEventBatch::Rescan) => {
                            info!("File watcher requested rescan, reloading mocks...");
                            if let Err(e) = state.reload_mocks().await {
                                error!(error = %e, "Failed to reload mocks after rescan");
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            warn!(error = %e, "File watch error");
                        }
                    }
                }
            }
        }
    });

    Ok(handle)
}
