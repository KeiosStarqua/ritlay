use crate::service::Service;
use crate::sync::{conflict_label, job_account_id, job_repository_id, SyncReport};
use relay_core::config::parse_duration_secs;
use relay_core::error::Result;
use relay_core::{now_unix, Job, JobKind, JobStatus, Repository, RitlayError, SyncMode};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

impl Service {
    pub async fn run_job(&self, job: &Job) -> Result<()> {
        let result = self.dispatch_job(job).await;
        if let Err(err) = &result {
            if let Err(db_err) = self.store.fail_job(
                &job.id,
                &err.to_string(),
                self.config.network.retry_limit,
                self.config.network.retry_base_secs,
            ) {
                tracing::warn!("failed to record job failure {}: {}", job.id, db_err);
            }
        }
        result
    }

    async fn dispatch_job(&self, job: &Job) -> Result<()> {
        match job.kind {
            JobKind::Sync => {
                let repo_ref = job_repository_id(job).ok_or_else(|| {
                    RitlayError::Invalid("sync job missing repository id".to_string())
                })?;
                match self.sync_repository(&repo_ref, false).await {
                    Ok(_) => Ok(()),
                    Err(err) => {
                        if let Err(note) = self.note_sync_error(&repo_ref, &err) {
                            tracing::warn!("failed to record sync error for {repo_ref}: {note}");
                        }
                        Err(err)
                    }
                }
            }
            JobKind::Discover => {
                let account_id = job_account_id(job).ok_or_else(|| {
                    RitlayError::Invalid("discover job missing account id".to_string())
                })?;
                self.discover_account(&account_id).await.map(|_| ())
            }
        }
    }

    fn note_sync_error(&self, repo_ref: &str, err: &RitlayError) -> Result<()> {
        let Some(repo) = self.store.get_repository(repo_ref)? else {
            return Ok(());
        };
        let offline = matches!(
            err,
            RitlayError::Offline(_)
                | RitlayError::Provider(relay_core::ProviderError::Network(_))
                | RitlayError::Provider(relay_core::ProviderError::RateLimited(_))
        );
        let status = if offline { "offline" } else { "pending" };
        let detail = err.to_string();
        self.store
            .set_repository_status(&repo.id, status, Some(&detail), None)?;
        let payload = serde_json::json!({"status": status, "error": detail}).to_string();
        self.store
            .record_event("sync_error", Some(&repo.id), &payload)?;
        if offline {
            self.store
                .record_sync_run(&repo.id, status, &detail)?;
        }
        Ok(())
    }

    pub async fn process_queue_once(&self, max_concurrent: usize) -> Result<usize> {
        if self.paused() || max_concurrent == 0 {
            return Ok(0);
        }
        let lease_secs = self.config.daemon.job_lease_secs.max(1);
        let mut jobs = Vec::new();
        for _ in 0..max_concurrent {
            match self.store.claim_next_job(lease_secs)? {
                Some(job) => jobs.push(job),
                None => break,
            }
        }
        if jobs.is_empty() {
            return Ok(0);
        }
        let count = jobs.len();
        let semaphore = Arc::new(Semaphore::new(max_concurrent));
        let mut set = JoinSet::new();
        for job in jobs {
            let service = self.clone();
            let semaphore = semaphore.clone();
            let _ = set.spawn(async move {
                let _permit = semaphore.acquire_owned().await.ok();
                match service.run_job(&job).await {
                    Ok(()) => {
                        if let Err(err) = service.store.complete_job(&job.id) {
                            tracing::warn!("failed to complete job {}: {}", job.id, err);
                        }
                    }
                    Err(err) => {
                        tracing::warn!("job {} failed: {}", job.id, err);
                    }
                }
            });
        }
        while let Some(joined) = set.join_next().await {
            if let Err(err) = joined {
                tracing::warn!("job task failed: {err}");
            }
        }
        Ok(count)
    }

    pub async fn sync_blocking(&self, repository: &str, dry_run: bool) -> Result<SyncReport> {
        let repo = self
            .store
            .get_repository(repository)?
            .ok_or_else(|| RitlayError::NotFound(format!("repository not found: {repository}")))?;
        if dry_run {
            return self.sync_repository(&repo.id, true).await;
        }
        if self.paused() {
            return self.sync_repository(&repo.id, false).await;
        }
        self.forget_report(&repo.id);

        let mut job_id = self.find_active_sync_job(&repo.id)?.map(|job| job.id);
        if job_id.is_none() && !self.store.has_active_job(JobKind::Sync, Some(&repo.id), None)? {
            let payload = serde_json::json!({"repository_id": repo.id}).to_string();
            let job = self.store.enqueue_job(
                JobKind::Sync,
                Some(&repo.id),
                None,
                &payload,
                0,
            )?;
            job_id = Some(job.id);
        }
        if job_id.is_none() {
            job_id = self.find_active_sync_job(&repo.id)?.map(|job| job.id);
        }
        let Some(job_id) = job_id else {
            return self.sync_repository(&repo.id, false).await;
        };

        let deadline = tokio::time::Instant::now() + Duration::from_secs(600);
        loop {
            let max = self.config.daemon.max_concurrent_jobs.max(1);
            let _ = self.process_queue_once(max).await?;
            if let Some(job) = self.store.get_job(&job_id)? {
                match job.status {
                    JobStatus::Succeeded => {
                        if let Some(report) = self.recall_report(&repo.id) {
                            return Ok(report);
                        }
                        return self.report_from_state(&repo.id, &job);
                    }
                    JobStatus::Failed => {
                        let err = job.last_error.clone().unwrap_or_default();
                        let repo_now = self
                            .store
                            .get_repository(&repo.id)?
                            .unwrap_or_else(|| repo.clone());
                        if repo_now.status == "offline" || err.starts_with("offline:") {
                            let detail = if err.is_empty() {
                                repo_now.status_detail.clone().unwrap_or_default()
                            } else {
                                err
                            };
                            return Ok(SyncReport {
                                repository: repo_now.name,
                                dry_run: false,
                                status: "offline".to_string(),
                                pushed: Vec::new(),
                                conflicts: Vec::new(),
                                planned: Vec::new(),
                                detail,
                            });
                        }
                        return Err(RitlayError::Git(if err.is_empty() {
                            format!("sync job {} failed", job.id)
                        } else {
                            err
                        }));
                    }
                    JobStatus::Cancelled => {
                        return Err(RitlayError::Git(format!(
                            "sync job {} cancelled",
                            job.id
                        )));
                    }
                    _ => {}
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(SyncReport {
                    repository: repo.name.clone(),
                    dry_run: false,
                    status: "pending".to_string(),
                    pushed: Vec::new(),
                    conflicts: Vec::new(),
                    planned: Vec::new(),
                    detail: format!("timed out waiting for sync job {job_id}"),
                });
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn find_active_sync_job(&self, repo_id: &str) -> Result<Option<Job>> {
        Ok(self
            .store
            .list_jobs(500)?
            .into_iter()
            .find(|job| {
                job.kind == JobKind::Sync
                    && job.repository_id.as_deref() == Some(repo_id)
                    && matches!(job.status, JobStatus::Queued | JobStatus::Running)
            }))
    }

    fn report_from_state(&self, repo_id: &str, job: &Job) -> Result<SyncReport> {
        let repo = self
            .store
            .get_repository(repo_id)?
            .ok_or_else(|| RitlayError::NotFound(format!("repository not found: {repo_id}")))?;
        let open = self.store.list_conflicts(Some(&repo.id), true)?;
        let conflicts: Vec<String> = open.iter().map(conflict_label).collect();
        let mut status = match repo.status.as_str() {
            "synced" | "conflict" | "pending" | "offline" | "disabled" | "missing_remote" => {
                repo.status.clone()
            }
            _ => {
                if conflicts.is_empty() {
                    "synced".to_string()
                } else {
                    "conflict".to_string()
                }
            }
        };
        if !conflicts.is_empty() && status != "offline" {
            status = "conflict".to_string();
        }
        let detail = repo
            .status_detail
            .clone()
            .or_else(|| job.last_error.clone())
            .unwrap_or_else(|| repo.status.clone());
        Ok(SyncReport {
            repository: repo.name,
            dry_run: false,
            status,
            pushed: Vec::new(),
            conflicts,
            planned: Vec::new(),
            detail,
        })
    }
}

pub fn seed_jobs(service: &Service) -> Result<()> {
    let now = now_unix();
    let discovery_secs = parse_duration_secs(&service.config.scheduler.discovery_interval)
        .unwrap_or(1800)
        .max(1);
    for account in service.store.list_accounts()? {
        if service
            .store
            .has_active_job(JobKind::Discover, None, Some(&account.id))?
        {
            continue;
        }
        let due = match service.store.get_cursor(&account.id)? {
            None => true,
            Some((_, updated_at)) => now.saturating_sub(updated_at) >= discovery_secs as i64,
        };
        if due {
            let payload = serde_json::json!({"account_id": account.id}).to_string();
            service.store.enqueue_job(
                JobKind::Discover,
                None,
                Some(&account.id),
                &payload,
                10,
            )?;
        }
    }
    for repo in service.store.list_repositories()? {
        if repo.policy.mode == SyncMode::Disabled {
            continue;
        }
        if service
            .store
            .has_active_job(JobKind::Sync, Some(&repo.id), None)?
        {
            continue;
        }
        let interval_secs = sync_interval_secs(&service.config, &repo, now);
        let due = match repo.last_sync_at {
            None => true,
            Some(last) => now.saturating_sub(last) >= interval_secs as i64,
        };
        if due {
            let payload = serde_json::json!({"repository_id": repo.id}).to_string();
            service
                .store
                .enqueue_job(JobKind::Sync, Some(&repo.id), None, &payload, 0)?;
        }
    }
    Ok(())
}

pub fn sync_interval_secs(config: &relay_core::Config, repo: &Repository, now: i64) -> u64 {
    if let Some(interval) = config
        .override_for(&repo.name)
        .and_then(|entry| entry.interval.as_deref())
    {
        if let Ok(secs) = parse_duration_secs(interval) {
            return secs.max(1);
        }
    }
    let scheduler = &config.scheduler;
    let (configured, default_secs) = match repo.last_sync_at {
        Some(last) if now.saturating_sub(last) <= 86_400 => {
            (&scheduler.active_interval, 300)
        }
        Some(last) if now.saturating_sub(last) <= 7 * 86_400 => {
            (&scheduler.normal_interval, 1800)
        }
        _ => (&scheduler.inactive_interval, 21_600),
    };
    parse_duration_secs(configured).unwrap_or(default_secs).max(1)
}
