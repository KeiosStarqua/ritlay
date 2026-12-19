use crate::scheduler::seed_jobs;
use crate::service::Service;
use crate::ipc;
use relay_core::error::Result;
use relay_core::{Config, Paths};
use std::sync::Arc;
use std::time::Duration;
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::Notify;

pub async fn run(config: Config, paths: Paths) -> Result<()> {
    let service = Service::new(config, paths.clone())?;

    if let Some(parent) = paths.pid_path().parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(paths.pid_path(), format!("{}\n", std::process::id()))?;

    let shutdown = Arc::new(Notify::new());
    let ipc_service = service.clone();
    let ipc_paths = paths.clone();
    let ipc_shutdown = shutdown.clone();
    let mut ipc_task = tokio::spawn(async move {
        if let Err(err) = ipc::serve(ipc_service, ipc_paths, ipc_shutdown).await {
            tracing::warn!("ipc server failed: {err}");
        }
    });

    let mut sigint = signal(SignalKind::interrupt())?;
    let mut sigterm = signal(SignalKind::terminate())?;
    let mut ticker = tokio::time::interval(Duration::from_secs(5));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    loop {
        tokio::select! {
            _ = shutdown.notified() => break,
            _ = sigint.recv() => break,
            _ = sigterm.recv() => break,
            _ = ticker.tick() => {
                if service.paused() {
                    continue;
                }
                if let Err(err) = seed_jobs(&service) {
                    tracing::warn!("failed to seed jobs: {err}");
                }
                let max_concurrent = service.config.daemon.max_concurrent_jobs.max(1);
                if let Err(err) = service.process_queue_once(max_concurrent).await {
                    tracing::warn!("failed to process job queue: {err}");
                }
            }
        }
    }

    shutdown.notify_waiters();
    let timeout = Duration::from_secs(service.config.daemon.shutdown_timeout_secs.max(1));
    if tokio::time::timeout(timeout, &mut ipc_task).await.is_err() {
        ipc_task.abort();
    }
    let _ = std::fs::remove_file(paths.pid_path());
    Ok(())
}
