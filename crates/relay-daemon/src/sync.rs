use crate::service::Service;
use relay_core::engine::plan_three_way;
use relay_core::error::Result;
use relay_core::ports::{CreateRepositoryRequest, ProviderError};
use relay_core::{
    new_id, now_unix, Conflict, ProviderKind, RefKind, RefRelation, RefSnapshot, RemoteRepository,
    Repository, RitlayError, SyncAction, SyncMode, Visibility,
};
use relay_git::GitError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport {
    pub repository: String,
    pub dry_run: bool,
    pub status: String,
    pub pushed: Vec<String>,
    pub conflicts: Vec<String>,
    pub planned: Vec<String>,
    pub detail: String,
}

pub(crate) fn map_git(err: GitError) -> RitlayError {
    if err.is_network() {
        RitlayError::Offline(err.to_string())
    } else {
        RitlayError::Git(err.to_string())
    }
}

pub(crate) fn remote_fetch_url(remote: &RemoteRepository) -> String {
    if !remote.clone_url.is_empty() {
        remote.clone_url.clone()
    } else {
        remote.push_url.clone()
    }
}

pub(crate) fn remote_push_url(remote: &RemoteRepository) -> String {
    if !remote.push_url.is_empty() {
        remote.push_url.clone()
    } else {
        remote.clone_url.clone()
    }
}

pub(crate) fn select_pair(
    remotes: &[RemoteRepository],
) -> Option<(RemoteRepository, RemoteRepository)> {
    if remotes.len() < 2 {
        return None;
    }
    let mut sorted = remotes.to_vec();
    sorted.sort_by(|a, b| {
        (a.provider.as_str(), &a.account_id, &a.external_id).cmp(&(
            b.provider.as_str(),
            &b.account_id,
            &b.external_id,
        ))
    });
    let left = sorted
        .iter()
        .find(|remote| remote.provider == ProviderKind::GitHub)
        .cloned()
        .unwrap_or_else(|| sorted[0].clone());
    let right = sorted
        .iter()
        .find(|remote| {
            remote.provider == ProviderKind::Tangled && remote.account_id != left.account_id
        })
        .cloned()
        .or_else(|| {
            sorted
                .iter()
                .find(|remote| remote.account_id != left.account_id)
                .cloned()
        })?;
    Some((left, right))
}

pub(crate) fn full_ref(kind: RefKind, name: &str) -> String {
    match kind {
        RefKind::Branch => format!("refs/heads/{name}"),
        RefKind::Tag => format!("refs/tags/{name}"),
    }
}

pub(crate) fn conflict_label(conflict: &Conflict) -> String {
    format!(
        "{}:{}: {}",
        conflict.ref_kind.as_str(),
        conflict.ref_name,
        conflict.reason
    )
}

fn opt_oid(oid: Option<&String>) -> String {
    oid.cloned().unwrap_or_else(|| "none".to_string())
}

fn payload_field(payload: &str, keys: &[&str]) -> Option<String> {
    let trimmed = payload.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            for key in keys {
                if let Some(found) = value.get(*key).and_then(|v| v.as_str()) {
                    if !found.is_empty() {
                        return Some(found.to_string());
                    }
                }
            }
        }
        None
    } else {
        Some(trimmed.to_string())
    }
}

pub(crate) fn job_repository_id(job: &relay_core::Job) -> Option<String> {
    job.repository_id
        .clone()
        .filter(|id| !id.is_empty())
        .or_else(|| {
            payload_field(
                &job.payload,
                &["repository_id", "repo_id", "repository", "repo", "id"],
            )
        })
}

pub(crate) fn job_account_id(job: &relay_core::Job) -> Option<String> {
    job.account_id
        .clone()
        .filter(|id| !id.is_empty())
        .or_else(|| payload_field(&job.payload, &["account_id", "account", "id"]))
}

impl Service {
    pub(crate) fn cache_dir_for(&self, repository_id: &str) -> PathBuf {
        self.paths
            .cache_dir()
            .join(format!("{repository_id}.git"))
    }

    pub(crate) async fn ensure_bare_cache(&self, repository_id: &str) -> Result<PathBuf> {
        let cache = self.cache_dir_for(repository_id);
        if !cache.join("HEAD").exists() {
            self.git.init_bare(&cache).await.map_err(map_git)?;
        }
        Ok(cache)
    }

    pub(crate) async fn fetch_pair(
        &self,
        repository_id: &str,
        left: &RemoteRepository,
        right: &RemoteRepository,
    ) -> Result<PathBuf> {
        let cache = self.ensure_bare_cache(repository_id).await?;
        self.git
            .fetch(&cache, &remote_fetch_url(left), left.provider.as_str())
            .await
            .map_err(map_git)?;
        self.git
            .fetch(&cache, &remote_fetch_url(right), right.provider.as_str())
            .await
            .map_err(map_git)?;
        Ok(cache)
    }

    fn finish_sync_report(&self, repo: &Repository, report: SyncReport) -> Result<SyncReport> {
        if report.dry_run {
            return Ok(report);
        }
        let now = now_unix();
        self.store.set_repository_status(
            &repo.id,
            &report.status,
            Some(&report.detail),
            Some(now),
        )?;
        self.store
            .record_sync_run(&repo.id, &report.status, &report.detail)?;
        let payload = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
        self.store.record_event("sync", Some(&repo.id), &payload)?;
        self.remember_report(&repo.id, &report);
        Ok(report)
    }

    fn missing_remote_report(
        &self,
        repo: &Repository,
        dry_run: bool,
        detail: String,
    ) -> Result<SyncReport> {
        let report = SyncReport {
            repository: repo.name.clone(),
            dry_run,
            status: "missing_remote".to_string(),
            pushed: Vec::new(),
            conflicts: Vec::new(),
            planned: Vec::new(),
            detail,
        };
        self.finish_sync_report(repo, report)
    }

    pub async fn sync_repository(&self, repository: &str, dry_run: bool) -> Result<SyncReport> {
        let repo = self
            .store
            .get_repository(repository)?
            .ok_or_else(|| RitlayError::NotFound(format!("repository not found: {repository}")))?;

        if repo.policy.mode == SyncMode::Disabled {
            let report = SyncReport {
                repository: repo.name.clone(),
                dry_run,
                status: "disabled".to_string(),
                pushed: Vec::new(),
                conflicts: Vec::new(),
                planned: Vec::new(),
                detail: "sync disabled by policy".to_string(),
            };
            return self.finish_sync_report(&repo, report);
        }

        let mut repo = repo;
        if repo.remotes.len() < 2 {
            if !dry_run && repo.policy.auto_create && repo.remotes.len() == 1 {
                let existing = repo.remotes[0].clone();
                if let Some(remote) = self.try_create_missing_remote(&repo, &existing).await? {
                    self.store.upsert_remote(&repo.id, &remote)?;
                    let payload = serde_json::json!({
                        "account_id": remote.account_id,
                        "provider": remote.provider.as_str(),
                        "name": remote.name,
                        "external_id": remote.external_id,
                    })
                    .to_string();
                    self.store
                        .record_event("remote_created", Some(&repo.id), &payload)?;
                    repo = self
                        .store
                        .get_repository(&repo.id)?
                        .ok_or_else(|| RitlayError::NotFound(repo.id.clone()))?;
                }
            }
            if repo.remotes.len() < 2 {
                let detail = if repo.remotes.is_empty() {
                    "repository has no remotes".to_string()
                } else if repo.policy.auto_create {
                    format!(
                        "missing remote for repository {}: no supported candidate account or provider cannot create repositories",
                        repo.name
                    )
                } else {
                    format!(
                        "missing remote for repository {}: one remote and auto_create is disabled",
                        repo.name
                    )
                };
                return self.missing_remote_report(&repo, dry_run, detail);
            }
        }

        let Some((left, right)) = select_pair(&repo.remotes) else {
            return self.missing_remote_report(
                &repo,
                dry_run,
                "unable to select two remotes".to_string(),
            );
        };
        let cache = self.fetch_pair(&repo.id, &left, &right).await?;

        let left_branches = self
            .git
            .list_refs(&cache, left.provider.as_str(), RefKind::Branch)
            .await
            .map_err(map_git)?;
        let left_tags = self
            .git
            .list_refs(&cache, left.provider.as_str(), RefKind::Tag)
            .await
            .map_err(map_git)?;
        let right_branches = self
            .git
            .list_refs(&cache, right.provider.as_str(), RefKind::Branch)
            .await
            .map_err(map_git)?;
        let right_tags = self
            .git
            .list_refs(&cache, right.provider.as_str(), RefKind::Tag)
            .await
            .map_err(map_git)?;

        let mut pushed = Vec::new();
        let mut conflicts = Vec::new();
        let mut planned = Vec::new();
        let mut would_push = false;

        for kind in [RefKind::Branch, RefKind::Tag] {
            let enabled = match kind {
                RefKind::Branch => repo.policy.sync_branches,
                RefKind::Tag => repo.policy.sync_tags,
            };
            if !enabled {
                continue;
            }
            let lrefs = match kind {
                RefKind::Branch => &left_branches,
                RefKind::Tag => &left_tags,
            };
            let rrefs = match kind {
                RefKind::Branch => &right_branches,
                RefKind::Tag => &right_tags,
            };
            let mut names = BTreeSet::new();
            names.extend(lrefs.keys().cloned());
            names.extend(rrefs.keys().cloned());

            for name in names {
                let left_oid = lrefs.get(&name);
                let right_oid = rrefs.get(&name);
                if left_oid.is_none() && right_oid.is_none() {
                    continue;
                }
                let snapshot = self.store.get_snapshot(
                    &repo.id,
                    &left.account_id,
                    &right.account_id,
                    kind,
                    &name,
                )?;
                let last = snapshot.as_ref().and_then(|s| s.last_synced_oid.clone());
                let relation = match (left_oid, right_oid) {
                    (Some(l), Some(r)) if l == r => RefRelation::Equal,
                    (Some(l), Some(r)) => {
                        if kind == RefKind::Tag {
                            RefRelation::Diverged
                        } else {
                            let right_ahead =
                                self.git.is_ancestor(&cache, l, r).await.map_err(map_git)?;
                            if right_ahead {
                                RefRelation::RightAhead
                            } else {
                                let left_ahead =
                                    self.git.is_ancestor(&cache, r, l).await.map_err(map_git)?;
                                if left_ahead {
                                    RefRelation::LeftAhead
                                } else {
                                    RefRelation::Diverged
                                }
                            }
                        }
                    }
                    (Some(_), None) => RefRelation::LeftOnly,
                    (None, Some(_)) => RefRelation::RightOnly,
                    (None, None) => continue,
                };

                let mut action = plan_three_way(
                    kind,
                    last.as_deref(),
                    left_oid.map(String::as_str),
                    right_oid.map(String::as_str),
                    relation,
                    repo.policy.mode,
                );
                let target_remote = match action {
                    SyncAction::PushLeftToRight => Some(&right),
                    SyncAction::PushRightToLeft => Some(&left),
                    _ => None,
                };
                let mut visibility_reason = None;
                if let Some(target) = target_remote {
                    if repo.visibility == Visibility::Private && !target.private {
                        visibility_reason = Some(format!(
                            "visibility: private repository cannot push to non-private remote {} (left={} right={})",
                            target.account_id,
                            opt_oid(left_oid),
                            opt_oid(right_oid)
                        ));
                        action = SyncAction::CreateConflict;
                    }
                }

                match action {
                    SyncAction::Skip => {
                        if left_oid.is_some() && left_oid == right_oid {
                            if !dry_run {
                                let oid = left_oid.expect("checked some").clone();
                                self.store.upsert_snapshot(&RefSnapshot {
                                    repository_id: repo.id.clone(),
                                    left_account_id: left.account_id.clone(),
                                    right_account_id: right.account_id.clone(),
                                    ref_kind: kind,
                                    ref_name: name.clone(),
                                    left_oid: Some(oid.clone()),
                                    right_oid: Some(oid.clone()),
                                    last_synced_oid: Some(oid),
                                    updated_at: now_unix(),
                                })?;
                                self.store.resolve_conflicts_for_ref(
                                    &repo.id,
                                    &left.account_id,
                                    &right.account_id,
                                    kind,
                                    &name,
                                    "synced",
                                )?;
                            }
                        }
                    }
                    SyncAction::CreateConflict | SyncAction::RequiresReview => {
                        let reason = visibility_reason.unwrap_or_else(|| match action {
                            SyncAction::RequiresReview => format!(
                                "requires review: {} {} left={} right={} last_synced={}",
                                kind.as_str(),
                                name,
                                opt_oid(left_oid),
                                opt_oid(right_oid),
                                last.clone().unwrap_or_else(|| "none".to_string())
                            ),
                            _ if kind == RefKind::Tag
                                && left_oid.is_some()
                                && right_oid.is_some()
                                && left_oid != right_oid =>
                            {
                                format!(
                                    "tag modified: {} left={} right={} last_synced={}",
                                    name,
                                    opt_oid(left_oid),
                                    opt_oid(right_oid),
                                    last.clone().unwrap_or_else(|| "none".to_string())
                                )
                            }
                            _ if relation == RefRelation::Diverged => format!(
                                "diverged branch: {} left={} right={} last_synced={}",
                                name,
                                opt_oid(left_oid),
                                opt_oid(right_oid),
                                last.clone().unwrap_or_else(|| "none".to_string())
                            ),
                            _ => format!(
                                "{} conflict: {} left={} right={} last_synced={}",
                                kind.as_str(),
                                name,
                                opt_oid(left_oid),
                                opt_oid(right_oid),
                                last.clone().unwrap_or_else(|| "none".to_string())
                            ),
                        });
                        let label = format!("{}:{}: {}", kind.as_str(), name, reason);
                        planned.push(format!("conflict {}:{}", kind.as_str(), name));
                        conflicts.push(label);
                        if !dry_run {
                            let conflict = Conflict {
                                id: new_id(),
                                repository_id: repo.id.clone(),
                                ref_kind: kind,
                                ref_name: name.clone(),
                                left_account_id: left.account_id.clone(),
                                right_account_id: right.account_id.clone(),
                                left_oid: left_oid.cloned(),
                                right_oid: right_oid.cloned(),
                                last_synced_oid: last.clone(),
                                reason: reason.clone(),
                                status: "open".to_string(),
                                resolution: None,
                                created_at: now_unix(),
                                resolved_at: None,
                            };
                            self.store.upsert_conflict(&conflict)?;
                            let payload = serde_json::json!({
                                "kind": kind.as_str(),
                                "ref": name,
                                "reason": reason,
                                "left_oid": left_oid,
                                "right_oid": right_oid,
                                "last_synced_oid": last,
                            })
                            .to_string();
                            self.store
                                .record_event("conflict", Some(&repo.id), &payload)?;
                        }
                    }
                    SyncAction::PushLeftToRight | SyncAction::PushRightToLeft => {
                        let push_left = matches!(action, SyncAction::PushLeftToRight);
                        let (target, source_oid) = if push_left {
                            (&right, left_oid.cloned())
                        } else {
                            (&left, right_oid.cloned())
                        };
                        let Some(source_oid) = source_oid else {
                            continue;
                        };
                        let direction = if push_left {
                            "left->right"
                        } else {
                            "right->left"
                        };
                        let label = format!("{}:{} {}", kind.as_str(), name, direction);
                        planned.push(label.clone());
                        would_push = true;
                        if dry_run {
                            continue;
                        }
                        let remote_ref = full_ref(kind, &name);
                        let push_url = remote_push_url(target);
                        let list_url = remote_fetch_url(target);
                        self.git
                            .push_ref(&cache, &push_url, &source_oid, &remote_ref, None)
                            .await
                            .map_err(map_git)?;
                        let verified = self
                            .git
                            .ls_remote(&list_url, &remote_ref)
                            .await
                            .map_err(map_git)?;
                        if verified.as_deref() != Some(source_oid.as_str()) {
                            return Err(RitlayError::Git(format!(
                                "push verification failed for {} on {} (expected {}, got {})",
                                remote_ref,
                                target.account_id,
                                source_oid,
                                verified.as_deref().unwrap_or("none")
                            )));
                        }
                        self.store.upsert_snapshot(&RefSnapshot {
                            repository_id: repo.id.clone(),
                            left_account_id: left.account_id.clone(),
                            right_account_id: right.account_id.clone(),
                            ref_kind: kind,
                            ref_name: name.clone(),
                            left_oid: Some(source_oid.clone()),
                            right_oid: Some(source_oid.clone()),
                            last_synced_oid: Some(source_oid.clone()),
                            updated_at: now_unix(),
                        })?;
                        self.store.resolve_conflicts_for_ref(
                            &repo.id,
                            &left.account_id,
                            &right.account_id,
                            kind,
                            &name,
                            "synced",
                        )?;
                        let payload = serde_json::json!({
                            "kind": kind.as_str(),
                            "ref": name,
                            "direction": direction,
                            "oid": source_oid,
                        })
                        .to_string();
                        self.store
                            .record_event("push", Some(&repo.id), &payload)?;
                        pushed.push(label);
                    }
                }
            }
        }

        let (status, detail) = if !conflicts.is_empty() {
            (
                "conflict".to_string(),
                format!(
                    "{} conflict(s): {}",
                    conflicts.len(),
                    conflicts.join("; ")
                ),
            )
        } else if dry_run {
            if would_push {
                (
                    "pending".to_string(),
                    format!("dry-run: {} change(s) planned", planned.len()),
                )
            } else {
                ("synced".to_string(), "dry-run: no changes planned".to_string())
            }
        } else if pushed.is_empty() {
            ("synced".to_string(), "already in sync".to_string())
        } else {
            (
                "synced".to_string(),
                format!("{} ref(s) pushed", pushed.len()),
            )
        };

        let report = SyncReport {
            repository: repo.name.clone(),
            dry_run,
            status,
            pushed,
            conflicts,
            planned,
            detail,
        };
        self.finish_sync_report(&repo, report)
    }

    async fn try_create_missing_remote(
        &self,
        repo: &Repository,
        existing: &RemoteRepository,
    ) -> Result<Option<RemoteRepository>> {
        let mut seen = HashSet::new();
        let mut candidates = Vec::new();
        for account in self.config.accounts.iter().cloned().chain(
            self.store
                .list_accounts()?
                .into_iter(),
        ) {
            if account.id == existing.account_id || !seen.insert(account.id.clone()) {
                continue;
            }
            candidates.push(account);
        }
        candidates.sort_by(|a, b| {
            candidate_key(a, self, existing).cmp(&candidate_key(b, self, existing))
        });

        let timeout = Duration::from_secs(self.config.network.operation_timeout_secs.max(1));
        for candidate in candidates {
            let provider = match relay_providers::provider_for_account(&candidate, timeout) {
                Ok(provider) => provider,
                Err(ProviderError::Unsupported(_)) => continue,
                Err(err) => return Err(RitlayError::Provider(err)),
            };
            if !provider.capabilities().repository_creation {
                continue;
            }
            let request = CreateRepositoryRequest {
                name: repo.name.clone(),
                namespace: candidate
                    .namespace
                    .clone()
                    .or_else(|| candidate.handle.clone()),
                description: repo.description.clone(),
                private: matches!(repo.visibility, Visibility::Private | Visibility::Internal),
                default_branch: existing.default_branch.clone(),
            };
            match provider.create_repository(request).await {
                Ok(mut remote) => {
                    remote.account_id = candidate.id.clone();
                    remote.provider = candidate.provider;
                    if remote.namespace.is_empty() {
                        remote.namespace = candidate.owner().to_string();
                    }
                    if remote.clone_url.is_empty() {
                        remote.clone_url = remote.push_url.clone();
                    }
                    if remote.push_url.is_empty() {
                        remote.push_url = remote.clone_url.clone();
                    }
                    if remote.external_id.is_empty() {
                        return Err(RitlayError::Provider(ProviderError::Api(
                            "provider returned repository without external id".to_string(),
                        )));
                    }
                    return Ok(Some(remote));
                }
                Err(ProviderError::Unsupported(_)) => continue,
                Err(err) => return Err(RitlayError::Provider(err)),
            }
        }
        Ok(None)
    }

    pub async fn resolve_conflicts(&self, repository: &str, strategy: &str) -> Result<SyncReport> {
        let repo = self
            .store
            .get_repository(repository)?
            .ok_or_else(|| RitlayError::NotFound(format!("repository not found: {repository}")))?;
        if repo.remotes.len() < 2 {
            return self.missing_remote_report(
                &repo,
                false,
                "cannot resolve conflicts without two remotes".to_string(),
            );
        }
        let Some((left, right)) = select_pair(&repo.remotes) else {
            return self.missing_remote_report(
                &repo,
                false,
                "unable to select two remotes".to_string(),
            );
        };
        let prefer_left = parse_strategy(strategy, &left, &right)?;
        let cache = self.fetch_pair(&repo.id, &left, &right).await?;

        let left_branches = self
            .git
            .list_refs(&cache, left.provider.as_str(), RefKind::Branch)
            .await
            .map_err(map_git)?;
        let left_tags = self
            .git
            .list_refs(&cache, left.provider.as_str(), RefKind::Tag)
            .await
            .map_err(map_git)?;
        let right_branches = self
            .git
            .list_refs(&cache, right.provider.as_str(), RefKind::Branch)
            .await
            .map_err(map_git)?;
        let right_tags = self
            .git
            .list_refs(&cache, right.provider.as_str(), RefKind::Tag)
            .await
            .map_err(map_git)?;

        let open = self.store.list_conflicts(Some(&repo.id), true)?;
        let mut pushed = Vec::new();
        let resolution = if prefer_left { "left" } else { "right" };
        for conflict in open {
            if conflict.left_account_id != left.account_id
                || conflict.right_account_id != right.account_id
            {
                continue;
            }
            let kind = conflict.ref_kind;
            let name = conflict.ref_name.clone();
            let (lrefs, rrefs) = match kind {
                RefKind::Branch => (&left_branches, &right_branches),
                RefKind::Tag => (&left_tags, &right_tags),
            };
            let l_oid = lrefs.get(&name).cloned();
            let r_oid = rrefs.get(&name).cloned();
            let (source_oid, target, target_oid) = if prefer_left {
                (l_oid, &right, r_oid)
            } else {
                (r_oid, &left, l_oid)
            };
            let Some(source_oid) = source_oid else {
                continue;
            };
            if repo.visibility == Visibility::Private && !target.private {
                return Err(RitlayError::Conflict(format!(
                    "visibility: cannot push private repository {} to non-private remote {}",
                    repo.name, target.account_id
                )));
            }
            let remote_ref = full_ref(kind, &name);
            let list_url = remote_fetch_url(target);
            let already = target_oid.as_deref() == Some(source_oid.as_str());
            if !already {
                let push_url = remote_push_url(target);
                self.git
                    .push_ref(
                        &cache,
                        &push_url,
                        &source_oid,
                        &remote_ref,
                        target_oid.as_deref(),
                    )
                    .await
                    .map_err(map_git)?;
                let verified = self
                    .git
                    .ls_remote(&list_url, &remote_ref)
                    .await
                    .map_err(map_git)?;
                if verified.as_deref() != Some(source_oid.as_str()) {
                    return Err(RitlayError::Git(format!(
                        "resolution push verification failed for {} on {} (expected {}, got {})",
                        remote_ref,
                        target.account_id,
                        source_oid,
                        verified.as_deref().unwrap_or("none")
                    )));
                }
                pushed.push(format!(
                    "{}:{} {}",
                    kind.as_str(),
                    name,
                    if prefer_left {
                        "left->right"
                    } else {
                        "right->left"
                    }
                ));
            }
            self.store.upsert_snapshot(&RefSnapshot {
                repository_id: repo.id.clone(),
                left_account_id: left.account_id.clone(),
                right_account_id: right.account_id.clone(),
                ref_kind: kind,
                ref_name: name.clone(),
                left_oid: Some(source_oid.clone()),
                right_oid: Some(source_oid.clone()),
                last_synced_oid: Some(source_oid.clone()),
                updated_at: now_unix(),
            })?;
            self.store.resolve_conflicts_for_ref(
                &repo.id,
                &left.account_id,
                &right.account_id,
                kind,
                &name,
                resolution,
            )?;
            let payload = serde_json::json!({
                "kind": kind.as_str(),
                "ref": name,
                "strategy": resolution,
                "oid": source_oid,
                "forced": !already,
            })
            .to_string();
            self.store
                .record_event("resolve", Some(&repo.id), &payload)?;
        }

        let remaining = self.store.list_conflicts(Some(&repo.id), true)?;
        let conflicts: Vec<String> = remaining.iter().map(conflict_label).collect();
        let status = if conflicts.is_empty() {
            "synced"
        } else {
            "conflict"
        };
        let detail = if pushed.is_empty() && conflicts.is_empty() {
            format!("no open conflicts; strategy {}", strategy)
        } else {
            format!(
                "resolved {} conflict(s), {} remaining",
                pushed.len(),
                conflicts.len()
            )
        };
        let report = SyncReport {
            repository: repo.name.clone(),
            dry_run: false,
            status: status.to_string(),
            pushed,
            conflicts,
            planned: Vec::new(),
            detail,
        };
        self.finish_sync_report(&repo, report)
    }

    pub(crate) async fn histories_related(
        &self,
        existing: &Repository,
        candidate: &RemoteRepository,
    ) -> Result<bool> {
        let cache = self.ensure_bare_cache(&existing.id).await?;
        let candidate_url = remote_fetch_url(candidate);
        self.git
            .fetch(&cache, &candidate_url, "discover_candidate")
            .await
            .map_err(map_git)?;
        let candidate_branches = self
            .git
            .list_refs(&cache, "discover_candidate", RefKind::Branch)
            .await
            .map_err(map_git)?;
        let mut existing_branches = Vec::new();
        for (index, remote) in existing.remotes.iter().enumerate() {
            let namespace = format!("discover_existing_{index}");
            self.git
                .fetch(&cache, &remote_fetch_url(remote), &namespace)
                .await
                .map_err(map_git)?;
            let refs = self
                .git
                .list_refs(&cache, &namespace, RefKind::Branch)
                .await
                .map_err(map_git)?;
            existing_branches.extend(refs.into_values());
        }
        if candidate_branches.is_empty() && existing_branches.is_empty() {
            return Ok(true);
        }
        if candidate_branches.is_empty() || existing_branches.is_empty() {
            return Ok(false);
        }
        for candidate_oid in candidate_branches.values() {
            for existing_oid in &existing_branches {
                if candidate_oid == existing_oid {
                    return Ok(true);
                }
                if self
                    .git
                    .is_ancestor(&cache, candidate_oid, existing_oid)
                    .await
                    .map_err(map_git)?
                {
                    return Ok(true);
                }
                if self
                    .git
                    .is_ancestor(&cache, existing_oid, candidate_oid)
                    .await
                    .map_err(map_git)?
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

fn candidate_key(
    account: &relay_core::Account,
    service: &Service,
    existing: &RemoteRepository,
) -> (u8, u8, String) {
    let in_group = service.config.sync_groups.iter().any(|group| {
        group.accounts.iter().any(|a| a == &existing.account_id)
            && group.accounts.iter().any(|a| a == &account.id)
    });
    let preferred = match (existing.provider, account.provider) {
        (ProviderKind::GitHub, ProviderKind::Tangled)
        | (ProviderKind::Tangled, ProviderKind::GitHub) => 0,
        _ => 1,
    };
    (
        if in_group { 0 } else { 1 },
        preferred,
        account.id.clone(),
    )
}

fn parse_strategy(
    strategy: &str,
    left: &RemoteRepository,
    right: &RemoteRepository,
) -> Result<bool> {
    match strategy.trim().to_ascii_lowercase().as_str() {
        "left" | "left-to-right" | "left_to_right" => Ok(true),
        "right" | "right-to-left" | "right_to_left" => Ok(false),
        "github" => {
            if left.provider == ProviderKind::GitHub {
                Ok(true)
            } else if right.provider == ProviderKind::GitHub {
                Ok(false)
            } else {
                Err(RitlayError::Invalid(
                    "strategy github does not match either remote".to_string(),
                ))
            }
        }
        "tangled" => {
            if left.provider == ProviderKind::Tangled {
                Ok(true)
            } else if right.provider == ProviderKind::Tangled {
                Ok(false)
            } else {
                Err(RitlayError::Invalid(
                    "strategy tangled does not match either remote".to_string(),
                ))
            }
        }
        other => Err(RitlayError::Invalid(format!(
            "unknown conflict resolution strategy: {other}"
        ))),
    }
}

