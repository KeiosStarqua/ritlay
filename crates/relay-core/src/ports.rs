use crate::domain::{Account, ProviderKind, RemoteRepository};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ProviderError {
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("rate limited: {0}")]
    RateLimited(String),
    #[error("network error: {0}")]
    Network(String),
    #[error("provider API error: {0}")]
    Api(String),
    #[error("unsupported operation: {0}")]
    Unsupported(String),
}

impl ProviderError {
    pub fn is_network(&self) -> bool {
        matches!(self, Self::Network(_) | Self::RateLimited(_))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderCapabilities {
    pub repository_discovery: bool,
    pub repository_creation: bool,
    pub private_repositories: bool,
    pub repository_rename: bool,
    pub git_lfs: bool,
    pub releases: bool,
    pub issues: bool,
    pub pull_requests: bool,
    pub push_events: bool,
}

impl Default for ProviderCapabilities {
    fn default() -> Self {
        Self {
            repository_discovery: false,
            repository_creation: false,
            private_repositories: false,
            repository_rename: false,
            git_lfs: false,
            releases: false,
            issues: false,
            pull_requests: false,
            push_events: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepositoryPage {
    pub repositories: Vec<RemoteRepository>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRepositoryRequest {
    pub name: String,
    pub namespace: Option<String>,
    pub description: Option<String>,
    pub private: bool,
    pub default_branch: Option<String>,
}

#[async_trait]
pub trait GitProvider: Send + Sync {
    fn kind(&self) -> ProviderKind;

    fn capabilities(&self) -> ProviderCapabilities;

    async fn authenticate(&self) -> Result<Account, ProviderError>;

    async fn list_repositories(
        &self,
        cursor: Option<String>,
    ) -> Result<RepositoryPage, ProviderError>;

    async fn get_repository(
        &self,
        external_id: &str,
    ) -> Result<RemoteRepository, ProviderError>;

    async fn create_repository(
        &self,
        request: CreateRepositoryRequest,
    ) -> Result<RemoteRepository, ProviderError>;

    async fn get_remote_urls(
        &self,
        external_id: &str,
    ) -> Result<(String, String), ProviderError>;
}

/// Resolve a credential without storing secrets in config or SQLite.
///
/// Supported refs:
/// - `env:VAR_NAME`
/// - `keyring:name` (reads `RITLAY_KEYRING_<NAME>` until the OS keyring
///   backend is wired in; documented as a known limit)
pub fn resolve_credential(credential_ref: Option<&str>, defaults: &[&str]) -> Option<String> {
    if let Some(reference) = credential_ref {
        if let Some(var) = reference.strip_prefix("env:") {
            return std::env::var(var).ok().filter(|v| !v.is_empty());
        }
        if let Some(name) = reference.strip_prefix("keyring:") {
            let normalized: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_uppercase()
                    } else {
                        '_'
                    }
                })
                .collect();
            return std::env::var(format!("RITLAY_KEYRING_{normalized}"))
                .ok()
                .filter(|v| !v.is_empty());
        }
    }
    defaults
        .iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
}

/// Redact credentials embedded in URLs before logging or returning errors.
pub fn redact_url(url: &str) -> String {
    let Some(scheme) = url.find("://") else {
        return url.to_string();
    };
    let after = &url[scheme + 3..];
    let authority_end = after.find('/').unwrap_or(after.len());
    let authority = &after[..authority_end];
    if let Some(at) = authority.rfind('@') {
        format!("{}{}@{}", &url[..scheme + 3], "***", &after[at + 1..])
    } else {
        url.to_string()
    }
}

pub type ProviderMap = HashMap<String, std::sync::Arc<dyn GitProvider>>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_credentials_in_urls() {
        assert_eq!(
            redact_url("https://user:token@example.com/org/repo.git"),
            "https://***@example.com/org/repo.git"
        );
        assert_eq!(
            redact_url("https://example.com/org/repo.git"),
            "https://example.com/org/repo.git"
        );
    }
}
