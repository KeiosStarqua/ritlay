use crate::service::Service;
use relay_core::config::SyncGroup;
use relay_core::error::Result;
use relay_core::{Account, Config, ConflictPolicy, RitlayError, SyncMode, SyncPolicy, Visibility};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryReport {
    pub account: String,
    pub discovered: usize,
    pub created: usize,
    pub linked: usize,
    pub detail: String,
}

pub(crate) fn policy_for_account(config: &Config, account_id: &str, names: &[&str]) -> SyncPolicy {
    let group = config
        .sync_groups
        .iter()
        .find(|group| group.accounts.iter().any(|a| a == account_id));
    let mut policy = match group {
        Some(group) => policy_from_group(group),
        None => SyncPolicy::default(),
    };
    if let Some(override_cfg) = config
        .overrides
        .iter()
        .find(|entry| names.iter().any(|name| *name == entry.repository))
    {
        if let Some(mode) = override_cfg.mode {
            policy.mode = mode;
        }
        if let Some(priority) = &override_cfg.priority {
            policy.primary_account = Some(priority.clone());
        }
    }
    policy
}

fn policy_from_group(group: &SyncGroup) -> SyncPolicy {
    SyncPolicy {
        mode: group.mode.unwrap_or(SyncMode::Bidirectional),
        primary_account: group.primary.clone(),
        conflict_policy: ConflictPolicy::Manual,
        sync_branches: group.refs.branches,
        sync_tags: group.refs.tags,
        sync_lfs: group.refs.lfs,
        auto_create: group.auto_create,
        auto_delete: group.auto_delete,
        allow_force_push: group.force_push,
    }
}

impl Service {
    pub async fn discover_account(&self, account_id: &str) -> Result<DiscoveryReport> {
        let account = if let Some(account) = self.store.get_account(account_id)? {
            account
        } else if let Some(account) = self.config.account(account_id).cloned() {
            self.store.upsert_account(&account)?;
            account
        } else {
            return Err(RitlayError::NotFound(format!(
                "account not found: {account_id}"
            )));
        };

        if account.is_local_only() {
            return Ok(DiscoveryReport {
                account: account.id,
                discovered: 0,
                created: 0,
                linked: 0,
                detail: "local registration account (provider discovery skipped)".to_string(),
            });
        }

        let timeout = Duration::from_secs(self.config.network.operation_timeout_secs.max(1));
        let provider = relay_providers::provider_for_account(&account, timeout)?;
        let mut cursor = self
            .store
            .get_cursor(&account.id)?
            .and_then(|(cursor, _)| cursor);
        let mut discovered = 0usize;
        let mut created = 0usize;
        let mut linked = 0usize;

        loop {
            let page = provider.list_repositories(cursor.clone()).await?;
            for mut remote in page.repositories {
                remote.account_id = account.id.clone();
                remote.provider = account.provider;
                discovered += 1;
                if let Some(existing) = self
                    .store
                    .find_repository_by_remote(&account.id, &remote.external_id)?
                {
                    self.store.upsert_remote(&existing.id, &remote)?;
                    continue;
                }
                if let Some(candidate) = self.store.find_repository_by_name(&remote.name)? {
                    if self.histories_related(&candidate, &remote).await? {
                        self.store.upsert_remote(&candidate.id, &remote)?;
                        linked += 1;
                        continue;
                    }
                }
                let logical_name = format!("{}:{}", account.id, remote.name);
                if let Some(existing) = self.store.find_repository_by_name(&logical_name)? {
                    self.store.upsert_remote(&existing.id, &remote)?;
                    linked += 1;
                    continue;
                }
                let policy = policy_for_account(
                    &self.config,
                    &account.id,
                    &[logical_name.as_str(), remote.name.as_str()],
                );
                let visibility = if remote.private {
                    Visibility::Private
                } else {
                    Visibility::Public
                };
                let repo = self.store.create_repository(
                    &logical_name,
                    remote.description.as_deref(),
                    visibility,
                    &policy,
                )?;
                self.store.upsert_remote(&repo.id, &remote)?;
                created += 1;
            }
            match page.next_cursor {
                Some(next) if !next.is_empty() => {
                    if cursor.as_deref() == Some(next.as_str()) {
                        break;
                    }
                    cursor = Some(next);
                }
                _ => break,
            }
        }

        self.store.set_cursor(&account.id, None)?;
        let detail = format!(
            "discovered {} repository remote(s): {} created, {} linked",
            discovered, created, linked
        );
        let payload = serde_json::json!({
            "account": account.id,
            "discovered": discovered,
            "created": created,
            "linked": linked,
        })
        .to_string();
        self.store.record_event("discovery", None, &payload)?;
        Ok(DiscoveryReport {
            account: account.id,
            discovered,
            created,
            linked,
            detail,
        })
    }

    pub async fn discover_all(&self) -> Result<Vec<DiscoveryReport>> {
        let mut accounts: Vec<Account> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for account in self
            .store
            .list_accounts()?
            .into_iter()
            .chain(self.config.accounts.iter().cloned())
        {
            if seen.insert(account.id.clone()) {
                accounts.push(account);
            }
        }
        let mut reports = Vec::with_capacity(accounts.len());
        for account in accounts {
            reports.push(self.discover_account(&account.id).await?);
        }
        Ok(reports)
    }
}
