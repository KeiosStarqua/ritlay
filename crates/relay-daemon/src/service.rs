use crate::sync::SyncReport;
use relay_core::error::Result;
use relay_core::{Config, Paths};
use relay_git::GitTransport;
use relay_store::Store;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Clone)]
pub struct Service {
    pub store: Arc<Store>,
    pub config: Arc<Config>,
    pub paths: Paths,
    pub git: Arc<GitTransport>,
    paused: Arc<AtomicBool>,
    reports: Arc<Mutex<HashMap<String, SyncReport>>>,
}

impl Service {
    pub fn new(config: Config, paths: Paths) -> Result<Arc<Self>> {
        paths.ensure_dirs()?;
        let store = Store::open(&paths.db_path())?;
        let timeout = Duration::from_secs(config.network.operation_timeout_secs.max(1));
        Ok(Arc::new(Self {
            store: Arc::new(store),
            config: Arc::new(config),
            paths,
            git: Arc::new(GitTransport::new(timeout)),
            paused: Arc::new(AtomicBool::new(false)),
            reports: Arc::new(Mutex::new(HashMap::new())),
        }))
    }

    pub fn paused(&self) -> bool {
        self.paused.load(Ordering::SeqCst)
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::SeqCst);
    }

    pub(crate) fn remember_report(&self, repo_id: &str, report: &SyncReport) {
        if let Ok(mut reports) = self.reports.lock() {
            reports.insert(repo_id.to_string(), report.clone());
        }
    }

    pub(crate) fn recall_report(&self, repo_id: &str) -> Option<SyncReport> {
        self.reports
            .lock()
            .ok()
            .and_then(|reports| reports.get(repo_id).cloned())
    }

    pub(crate) fn forget_report(&self, repo_id: &str) {
        if let Ok(mut reports) = self.reports.lock() {
            reports.remove(repo_id);
        }
    }
}
