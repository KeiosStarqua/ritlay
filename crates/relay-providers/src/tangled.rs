use async_trait::async_trait;
use relay_core::domain::{Account, ProviderKind, RemoteRepository};
use relay_core::ports::{
    CreateRepositoryRequest, GitProvider, ProviderCapabilities, ProviderError, RepositoryPage,
    resolve_credential,
};
use serde_json::Value;
use std::time::Duration;
use tangled::Tangled;

// Default knot documented by tangled-sdk; callers can override with account/request namespace.
const DEFAULT_TANGLED_KNOT: &str = "knot1.tangled.sh";
const LIST_REPOS_NSID: &str = "org.tangled.repo.listRepos";

pub struct TangledProvider {
    account: Account,
    credential: Option<String>,
    client: Tangled,
    timeout: Duration,
}

impl TangledProvider {
    pub fn new(account: Account, timeout: Duration) -> Result<Self, ProviderError> {
        let credential = resolve_credential(
            account.credential_ref.as_deref(),
            &["TANGLED_APP_PASSWORD", "TANGLED_PASSWORD"],
        );
        let client = Tangled::default();
        Ok(Self {
            account,
            credential,
            client,
            timeout,
        })
    }

    async fn with_timeout<T>(
        &self,
        future: impl std::future::Future<Output = Result<T, ProviderError>>,
    ) -> Result<T, ProviderError> {
        match tokio::time::timeout(self.timeout, future).await {
            Ok(result) => result,
            Err(_) => Err(ProviderError::Network(format!(
                "Tangled request timed out after {}s",
                self.timeout.as_secs()
            ))),
        }
    }

    fn identifier(&self) -> Result<&str, ProviderError> {
        self.account
            .handle
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.account
                    .namespace
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
            .ok_or_else(|| {
                ProviderError::Auth(
                    "Tangled account requires a handle or DID to resolve identity".into(),
                )
            })
    }

    fn default_handle(&self) -> String {
        self.account
            .handle
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.account
                    .namespace
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
            .unwrap_or("")
            .trim_start_matches('@')
            .to_owned()
    }

    fn remote_from_listed(
        &self,
        listed: ListedTangledRepo,
        default_handle: &str,
    ) -> RemoteRepository {
        let handle = listed
            .owner_handle
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or(default_handle)
            .trim_start_matches('@');
        let (clone_url, push_url) =
            tangled_clone_urls(listed.knot.as_deref(), handle, &listed.name);
        RemoteRepository {
            account_id: self.account.id.clone(),
            provider: ProviderKind::Tangled,
            external_id: listed.external_id,
            namespace: handle.to_owned(),
            name: listed.name,
            clone_url,
            push_url,
            description: listed.description,
            private: listed.private,
            default_branch: listed.default_branch,
        }
    }
}

#[async_trait]
impl GitProvider for TangledProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::Tangled
    }

    fn capabilities(&self) -> ProviderCapabilities {
        tangled_capabilities(self.credential.is_some(), self.identifier().is_ok())
    }

    async fn authenticate(&self) -> Result<Account, ProviderError> {
        self.with_timeout(async {
            let identifier = self.identifier()?.to_owned();
            let did = self
                .client
                .resolve_user(&identifier)
                .await
                .map_err(map_tangled_error)?;
            let identity = self
                .client
                .user(did)
                .identity()
                .send()
                .await
                .map_err(map_tangled_error)?;
            if let Some(password) = &self.credential {
                self.client
                    .login(identity.handle.clone(), password.clone())
                    .send()
                    .await
                    .map_err(map_login_error)?;
            }
            let mut resolved = self.account.clone();
            resolved.handle = Some(identity.handle);
            Ok(resolved)
        })
        .await
    }

    async fn list_repositories(
        &self,
        cursor: Option<String>,
    ) -> Result<RepositoryPage, ProviderError> {
        self.with_timeout(async {
            let identifier = self.identifier()?;
            let did = self
                .client
                .resolve_user(identifier)
                .await
                .map_err(map_tangled_error)?;
            let subject = did.as_str().to_owned();
            let cursor = cursor
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
            let mut params: Vec<(&str, &str)> =
                vec![("subject", subject.as_str()), ("limit", "100")];
            if let Some(cursor) = &cursor {
                params.push(("cursor", cursor.as_str()));
            }
            let payload: Value = self
                .client
                .get(LIST_REPOS_NSID, Some(&params))
                .await
                .map_err(map_tangled_error)?;
            let (listed, next_cursor) = parse_list_repos_response(&payload);
            let default_handle = self.default_handle();
            let repositories = listed
                .into_iter()
                .map(|repo| self.remote_from_listed(repo, &default_handle))
                .collect();
            Ok(RepositoryPage {
                repositories,
                next_cursor,
            })
        })
        .await
    }

    async fn get_repository(&self, external_id: &str) -> Result<RemoteRepository, ProviderError> {
        self.with_timeout(async {
            let repo_did: tangled::RepoDid = external_id.trim().parse().map_err(|_| {
                ProviderError::NotFound(format!("Tangled repository `{external_id}` was not found"))
            })?;
            let repo = self
                .client
                .resolver()
                .lookup_repo(&repo_did)
                .await
                .map_err(map_tangled_error)?;
            let handle = self.default_handle();
            let (clone_url, push_url) =
                tangled_clone_urls(repo.knot.as_deref(), &handle, &repo.name);
            let private = repo
                .manifest
                .get("private")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || repo
                    .manifest
                    .get("visibility")
                    .and_then(Value::as_str)
                    .is_some_and(|value| value.eq_ignore_ascii_case("private"));
            let default_branch = repo
                .refs
                .as_ref()
                .map(|refs| refs.default_branch.clone())
                .filter(|branch| !branch.is_empty())
                .or_else(|| {
                    repo.manifest
                        .get("defaultBranch")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|branch| !branch.is_empty())
                        .map(str::to_owned)
                });
            Ok(RemoteRepository {
                account_id: self.account.id.clone(),
                provider: ProviderKind::Tangled,
                external_id: repo.did.to_string(),
                namespace: handle,
                name: repo.name,
                clone_url,
                push_url,
                description: repo.description,
                private,
                default_branch,
            })
        })
        .await
    }

    async fn create_repository(
        &self,
        request: CreateRepositoryRequest,
    ) -> Result<RemoteRepository, ProviderError> {
        self.with_timeout(async {
            let password = self.credential.as_deref().ok_or_else(|| {
                ProviderError::Unsupported(
                    "Tangled repository creation requires an app password credential; set TANGLED_APP_PASSWORD/TANGLED_PASSWORD or configure credential_ref".into(),
                )
            })?;
            let identifier = self.identifier()?.to_owned();
            let account_handle = self
                .account
                .handle
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| identifier.clone());
            let knot = resolve_tangled_knot(
                request.namespace.as_deref(),
                self.account.namespace.as_deref(),
                &account_handle,
            )
            .to_owned();
            let authed = self
                .client
                .login(identifier, password.to_owned())
                .send()
                .await
                .map_err(map_login_error)?;
            let builder = authed
                .repos()
                .create()
                .name(request.name.clone())
                .knot(knot.clone())
                .maybe_description(request.description.clone())
                .maybe_default_branch(request.default_branch.clone())
                .maybe_visibility(
                    request
                        .private
                        .then_some(tangled::models::repos::Visibility::Private),
                );
            let created = builder.send().await.map_err(map_tangled_error)?;
            let handle = account_handle.trim_start_matches('@');
            let (clone_url, push_url) = tangled_clone_urls(Some(&knot), handle, &created.name);
            Ok(RemoteRepository {
                account_id: self.account.id.clone(),
                provider: ProviderKind::Tangled,
                external_id: created.did.to_string(),
                namespace: handle.to_owned(),
                name: created.name,
                clone_url,
                push_url,
                description: request.description,
                private: request.private,
                default_branch: request.default_branch,
            })
        })
        .await
    }

    async fn get_remote_urls(&self, external_id: &str) -> Result<(String, String), ProviderError> {
        let repository = self.get_repository(external_id).await?;
        Ok((repository.clone_url, repository.push_url))
    }
}

fn tangled_capabilities(has_credential: bool, has_identifier: bool) -> ProviderCapabilities {
    ProviderCapabilities {
        repository_discovery: true,
        // Creation needs an app password login; only advertise it when that credential is configured.
        repository_creation: has_credential && has_identifier,
        // Private visibility is not verified by the appview listing API used here.
        private_repositories: false,
        repository_rename: false,
        git_lfs: false,
        releases: false,
        issues: false,
        pull_requests: false,
        push_events: false,
    }
}

fn resolve_tangled_knot<'a>(
    request_namespace: Option<&'a str>,
    account_namespace: Option<&'a str>,
    handle: &str,
) -> &'a str {
    let handle = clean_handle(handle);
    let knot_override = |value: &&'a str| {
        let value = value.trim().trim_start_matches('@');
        !value.is_empty() && !value.eq_ignore_ascii_case(&handle)
    };
    request_namespace
        .map(str::trim)
        .filter(knot_override)
        .or_else(|| account_namespace.map(str::trim).filter(knot_override))
        .unwrap_or(DEFAULT_TANGLED_KNOT)
}

fn map_tangled_error(error: tangled::Error) -> ProviderError {
    match &error {
        tangled::Error::Transport { .. } => ProviderError::Network(error.to_string()),
        tangled::Error::Auth { .. } | tangled::Error::Unauthenticated => {
            ProviderError::Auth(error.to_string())
        }
        _ => {
            if error.is_not_found() {
                ProviderError::NotFound(error.to_string())
            } else if error.status().is_some_and(|status| status.as_u16() == 429) {
                ProviderError::RateLimited(error.to_string())
            } else if error
                .status()
                .is_some_and(|status| matches!(status.as_u16(), 401 | 403))
            {
                ProviderError::Auth(error.to_string())
            } else {
                ProviderError::Api(error.to_string())
            }
        }
    }
}

fn map_login_error(error: tangled::Error) -> ProviderError {
    let auth = matches!(
        &error,
        tangled::Error::Auth { .. } | tangled::Error::Unauthenticated
    ) || error
        .status()
        .is_some_and(|status| matches!(status.as_u16(), 400 | 401 | 403));
    if auth {
        ProviderError::Auth(error.to_string())
    } else {
        map_tangled_error(error)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ListedTangledRepo {
    external_id: String,
    name: String,
    owner_handle: Option<String>,
    knot: Option<String>,
    description: Option<String>,
    private: bool,
    default_branch: Option<String>,
}

fn parse_list_repos_response(root: &Value) -> (Vec<ListedTangledRepo>, Option<String>) {
    let items = root
        .as_array()
        .map(Vec::as_slice)
        .or_else(|| {
            root.get("items")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
        })
        .unwrap_or(&[]);
    let repos = items.iter().filter_map(parse_listed_repo).collect();
    (repos, response_cursor(root))
}

fn response_cursor(root: &Value) -> Option<String> {
    root.get("cursor")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            root.get("nextCursor")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .map(str::to_owned)
}

fn parse_listed_repo(item: &Value) -> Option<ListedTangledRepo> {
    if !item.is_object() {
        return None;
    }
    let value = item
        .get("value")
        .filter(|value| value.is_object())
        .unwrap_or(item);
    let declaration = value
        .get("declaration")
        .filter(|value| value.is_object())
        .or_else(|| item.get("declaration").filter(|value| value.is_object()));
    let name = str_field(value, "name")
        .or_else(|| str_field(value, "slug"))
        .or_else(|| declaration.and_then(|declaration| str_field(declaration, "name")))
        .or_else(|| str_field(item, "name"))
        .or_else(|| str_field(item, "slug"))?
        .to_owned();
    let owner_handle = str_field(value, "ownerHandle")
        .or_else(|| str_field(value, "handle"))
        .or_else(|| str_field(item, "ownerHandle"))
        .or_else(|| str_field(item, "handle"))
        .filter(|value| !value.starts_with("did:"))
        .map(clean_handle)
        .or_else(|| handle_from_owner(value))
        .or_else(|| handle_from_owner(item));
    let knot = str_field(value, "knot")
        .or_else(|| value.get("gitInfo").and_then(|git| str_field(git, "knot")))
        .or_else(|| value.get("git").and_then(|git| str_field(git, "knot")))
        .or_else(|| value.get("repo").and_then(|repo| str_field(repo, "knot")))
        .or_else(|| str_field(item, "knot"))
        .or_else(|| item.get("gitInfo").and_then(|git| str_field(git, "knot")))
        .map(str::to_owned);
    let nested_did = str_field(value, "repoDid")
        .or_else(|| str_field(value, "repo_did"))
        .or_else(|| str_field(value, "did"))
        .filter(|value| value.starts_with("did:"));
    let top_did = str_field(item, "repoDid")
        .or_else(|| str_field(item, "repo_did"))
        .or_else(|| str_field(item, "did"))
        .filter(|value| value.starts_with("did:"));
    let uri_did = value
        .get("uri")
        .and_then(Value::as_str)
        .and_then(at_uri_authority)
        .or_else(|| {
            item.get("uri")
                .and_then(Value::as_str)
                .and_then(at_uri_authority)
        })
        .filter(|value| value.starts_with("did:"));
    let external_id = nested_did
        .or(top_did)
        .or(uri_did)
        .or_else(|| {
            str_field(value, "repoDid")
                .or_else(|| str_field(value, "repo_did"))
                .or_else(|| str_field(value, "did"))
        })
        .or_else(|| {
            str_field(item, "repoDid")
                .or_else(|| str_field(item, "repo_did"))
                .or_else(|| str_field(item, "did"))
        })
        .or_else(|| value.get("uri").and_then(Value::as_str))
        .or_else(|| item.get("uri").and_then(Value::as_str))
        .unwrap_or(name.as_str())
        .to_owned();
    let description = str_field(value, "description")
        .or_else(|| str_field(item, "description"))
        .map(str::to_owned);
    let private = value
        .get("private")
        .and_then(Value::as_bool)
        .or_else(|| item.get("private").and_then(Value::as_bool))
        .or_else(|| {
            str_field(value, "visibility")
                .map(|visibility| visibility.eq_ignore_ascii_case("private"))
        })
        .or_else(|| {
            str_field(item, "visibility")
                .map(|visibility| visibility.eq_ignore_ascii_case("private"))
        })
        .unwrap_or(false);
    let default_branch = value
        .get("refs")
        .and_then(|refs| str_field(refs, "defaultBranch"))
        .or_else(|| {
            value
                .get("gitInfo")
                .and_then(|git| str_field(git, "defaultBranch"))
        })
        .or_else(|| str_field(value, "defaultBranch"))
        .or_else(|| {
            item.get("refs")
                .and_then(|refs| str_field(refs, "defaultBranch"))
        })
        .or_else(|| str_field(item, "defaultBranch"))
        .map(str::to_owned);
    Some(ListedTangledRepo {
        external_id,
        name,
        owner_handle,
        knot,
        description,
        private,
        default_branch,
    })
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn clean_handle(handle: &str) -> String {
    handle
        .trim()
        .trim_start_matches('@')
        .trim_matches('/')
        .to_owned()
}

fn handle_from_owner(value: &Value) -> Option<String> {
    let owner = value.get("owner")?;
    if let Some(handle) = owner
        .get("handle")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|handle| !handle.is_empty() && !handle.starts_with("did:"))
    {
        return Some(clean_handle(handle));
    }
    let raw = owner.as_str()?.trim();
    (!raw.is_empty() && !raw.starts_with("did:")).then(|| clean_handle(raw))
}

fn at_uri_authority(uri: &str) -> Option<&str> {
    uri.strip_prefix("at://")?
        .split('/')
        .next()
        .filter(|authority| !authority.is_empty())
}

fn tangled_clone_urls(knot: Option<&str>, handle: &str, name: &str) -> (String, String) {
    let handle = clean_handle(handle);
    let name = name.trim().trim_matches('/');
    let base = knot
        .and_then(normalise_knot_base)
        .unwrap_or_else(|| "https://tangled.org".to_owned());
    let url = format!("{base}/{handle}/{name}");
    (url.clone(), url)
}

fn normalise_knot_base(knot: &str) -> Option<String> {
    let raw = knot.trim().trim_end_matches('/');
    if raw.is_empty() {
        return None;
    }
    if raw.starts_with("did:web:") {
        return tangled::did_web::to_url(raw).ok();
    }
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Some(raw.to_owned());
    }
    if raw.contains("://") {
        return None;
    }
    Some(format!("https://{raw}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn clone_urls_respect_knot_and_avoid_duplicate_scheme() {
        assert_eq!(
            tangled_clone_urls(Some("knot.example.com"), "alice.test", "core"),
            (
                "https://knot.example.com/alice.test/core".into(),
                "https://knot.example.com/alice.test/core".into()
            )
        );
        assert_eq!(
            tangled_clone_urls(Some("https://knot.example.com/"), "@alice.test", "/core/").0,
            "https://knot.example.com/alice.test/core"
        );
        assert_eq!(
            tangled_clone_urls(Some("http://localhost:6555"), "alice.test", "core").0,
            "http://localhost:6555/alice.test/core"
        );
        assert_eq!(
            tangled_clone_urls(Some("did:web:knot.example.com"), "alice.test", "core").0,
            "https://knot.example.com/alice.test/core"
        );
        assert_eq!(
            tangled_clone_urls(None, "alice.test", "core"),
            (
                "https://tangled.org/alice.test/core".into(),
                "https://tangled.org/alice.test/core".into()
            )
        );
        assert_eq!(
            tangled_clone_urls(Some("ftp://bad.example.com"), "alice", "repo").0,
            "https://tangled.org/alice/repo"
        );
    }

    #[test]
    fn parses_list_repos_manifest_shape() {
        let payload = json!({
            "items": [{
                "uri": "at://did:plc:repo123/org.tangled.repo.manifest/self",
                "cid": "bafy",
                "value": {
                    "declaration": { "owner": "did:plc:owner", "name": "Core" },
                    "description": "A git forge",
                    "visibility": "private"
                }
            }],
            "cursor": "next-1"
        });
        let (repos, cursor) = parse_list_repos_response(&payload);
        assert_eq!(cursor.as_deref(), Some("next-1"));
        assert_eq!(repos.len(), 1);
        let repo = &repos[0];
        assert_eq!(repo.external_id, "did:plc:repo123");
        assert_eq!(repo.name, "Core");
        assert_eq!(repo.description.as_deref(), Some("A git forge"));
        assert!(repo.private);
        assert_eq!(repo.knot, None);
        assert_eq!(repo.owner_handle, None);
    }

    #[test]
    fn parses_actual_repo_view_fields_leniently() {
        let payload = json!({
            "items": [{
                "value": {
                    "name": "forge",
                    "repoDid": "did:plc:forge",
                    "knot": "knot.example.com",
                    "description": "Forges things",
                    "ownerHandle": "@alice.test"
                }
            }],
            "cursor": ""
        });
        let (repos, cursor) = parse_list_repos_response(&payload);
        assert_eq!(cursor, None);
        assert_eq!(repos.len(), 1);
        let repo = &repos[0];
        assert_eq!(repo.external_id, "did:plc:forge");
        assert_eq!(repo.name, "forge");
        assert_eq!(repo.knot.as_deref(), Some("knot.example.com"));
        assert_eq!(repo.owner_handle.as_deref(), Some("alice.test"));
        assert_eq!(repo.description.as_deref(), Some("Forges things"));
        assert!(!repo.private);
    }

    #[test]
    fn parses_top_level_fields_and_skips_malformed_items() {
        let payload = json!({
            "items": [
                {
                    "name": "top",
                    "repoDid": "did:plc:top",
                    "knot": "https://knot.test",
                    "description": "Top level",
                    "visibility": "private",
                    "refs": { "defaultBranch": "main" },
                    "owner": { "handle": "bob.test" }
                },
                { "uri": "at://did:plc:no-name/org.tangled.repo.manifest/self", "value": {} },
                "not-an-object"
            ]
        });
        let (repos, cursor) = parse_list_repos_response(&payload);
        assert_eq!(cursor, None);
        assert_eq!(repos.len(), 1);
        let repo = &repos[0];
        assert_eq!(repo.external_id, "did:plc:top");
        assert_eq!(repo.name, "top");
        assert_eq!(repo.knot.as_deref(), Some("https://knot.test"));
        assert_eq!(repo.owner_handle.as_deref(), Some("bob.test"));
        assert!(repo.private);
        assert_eq!(repo.default_branch.as_deref(), Some("main"));
    }

    #[test]
    fn tangled_capabilities_reflect_creation_requirements() {
        let disabled = tangled_capabilities(false, true);
        assert!(disabled.repository_discovery);
        assert!(!disabled.repository_creation);
        let enabled = tangled_capabilities(true, true);
        assert!(enabled.repository_creation);
        assert!(!enabled.private_repositories);
        assert!(!tangled_capabilities(true, false).repository_creation);
    }

    #[test]
    fn knot_override_ignores_owner_handle() {
        assert_eq!(
            resolve_tangled_knot(Some("alice.test"), None, "alice.test"),
            DEFAULT_TANGLED_KNOT
        );
        assert_eq!(
            resolve_tangled_knot(Some("knot.example.com"), None, "alice.test"),
            "knot.example.com"
        );
        assert_eq!(
            resolve_tangled_knot(None, Some("knot.example.com"), "alice.test"),
            "knot.example.com"
        );
        assert_eq!(
            resolve_tangled_knot(None, None, "alice.test"),
            DEFAULT_TANGLED_KNOT
        );
    }
}
