use relay_core::domain::{Account, ProviderKind};
use relay_core::ports::{GitProvider, ProviderError};
use std::sync::Arc;
use std::time::Duration;

mod github;
mod tangled;

pub use github::GitHubProvider;
pub use tangled::TangledProvider;

/// Build the provider implementation for an account.
pub fn provider_for_account(
    account: &Account,
    timeout: Duration,
) -> Result<Arc<dyn GitProvider>, ProviderError> {
    match account.provider {
        ProviderKind::GitHub => Ok(Arc::new(GitHubProvider::new(account.clone(), timeout)?)),
        ProviderKind::Tangled => Ok(Arc::new(TangledProvider::new(account.clone(), timeout)?)),
        ProviderKind::GitLab | ProviderKind::Forgejo | ProviderKind::Generic => {
            Err(ProviderError::Unsupported(format!(
                "provider `{}` is not supported by this build",
                account.provider
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(provider: ProviderKind) -> Account {
        Account {
            id: "test".into(),
            provider,
            namespace: None,
            handle: Some("tester".into()),
            credential_ref: None,
        }
    }

    #[test]
    fn unsupported_providers_fail_clearly() {
        for provider in [
            ProviderKind::GitLab,
            ProviderKind::Forgejo,
            ProviderKind::Generic,
        ] {
            let err = match provider_for_account(&account(provider), Duration::from_secs(5)) {
                Ok(_) => panic!("provider must be unsupported"),
                Err(error) => error,
            };
            assert!(matches!(err, ProviderError::Unsupported(_)));
        }
    }

    #[test]
    fn supported_providers_construct_without_credentials() {
        for provider_kind in [ProviderKind::GitHub, ProviderKind::Tangled] {
            let provider = provider_for_account(&account(provider_kind), Duration::from_secs(5))
                .expect("provider should construct");
            assert_eq!(provider.kind(), provider_kind);
        }
    }

    #[test]
    fn github_capabilities_cover_management() {
        let provider = provider_for_account(&account(ProviderKind::GitHub), Duration::from_secs(5))
            .expect("github provider");
        let capabilities = provider.capabilities();
        assert!(capabilities.repository_discovery);
        assert!(capabilities.repository_creation);
        assert!(capabilities.private_repositories);
        assert!(capabilities.repository_rename);
        assert!(capabilities.git_lfs);
        assert!(capabilities.releases);
        assert!(capabilities.issues);
        assert!(capabilities.pull_requests);
        assert!(capabilities.push_events);
    }

    #[test]
    fn tangled_capabilities_are_honest() {
        let provider =
            provider_for_account(&account(ProviderKind::Tangled), Duration::from_secs(5))
                .expect("tangled provider");
        let capabilities = provider.capabilities();
        assert!(capabilities.repository_discovery);
        assert!(!capabilities.repository_creation);
        assert!(!capabilities.private_repositories);
    }
}
