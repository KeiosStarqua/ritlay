use async_trait::async_trait;
use relay_core::domain::{Account, ProviderKind, RemoteRepository};
use relay_core::ports::{
    CreateRepositoryRequest, GitProvider, ProviderCapabilities, ProviderError, RepositoryPage,
    resolve_credential,
};
use reqwest::header::HeaderMap;
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;

const GITHUB_API_BASE: &str = "https://api.github.com";
const USER_AGENT: &str = concat!("ritlay/", env!("CARGO_PKG_VERSION"));
const PER_PAGE: u32 = 100;

pub struct GitHubProvider {
    account: Account,
    token: Option<String>,
    client: reqwest::Client,
}

impl GitHubProvider {
    pub fn new(account: Account, timeout: Duration) -> Result<Self, ProviderError> {
        let token = resolve_credential(
            account.credential_ref.as_deref(),
            &["GITHUB_TOKEN", "GH_TOKEN"],
        );
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .user_agent(USER_AGENT)
            .build()
            .map_err(|error| {
                ProviderError::Network(format!("failed to build GitHub HTTP client: {error}"))
            })?;
        Ok(Self {
            account,
            token,
            client,
        })
    }

    async fn request_raw(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(HeaderMap, String), ProviderError> {
        let token = self.token.as_deref().ok_or_else(|| {
            ProviderError::Auth(
                "GitHub token not configured; set GITHUB_TOKEN/GH_TOKEN or configure credential_ref"
                    .into(),
            )
        })?;
        let url = github_api_url(path);
        let mut request = self
            .client
            .request(method, &url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(body) = body {
            request = request.json(body);
        }
        let response = request
            .send()
            .await
            .map_err(|error| ProviderError::Network(format!("GitHub request failed: {error}")))?;
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().await.map_err(|error| {
            ProviderError::Network(format!("GitHub response could not be read: {error}"))
        })?;
        if !status.is_success() {
            return Err(map_github_error(status, &headers, &text));
        }
        Ok((headers, text))
    }

    async fn request_value(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ProviderError> {
        let (_, text) = self.request_raw(method, path, body).await?;
        parse_github_json(&text)
    }
}

#[async_trait]
impl GitProvider for GitHubProvider {
    fn kind(&self) -> ProviderKind {
        ProviderKind::GitHub
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            repository_discovery: true,
            repository_creation: true,
            private_repositories: true,
            repository_rename: true,
            git_lfs: true,
            releases: true,
            issues: true,
            pull_requests: true,
            push_events: true,
        }
    }

    async fn authenticate(&self) -> Result<Account, ProviderError> {
        let value = self.request_value(Method::GET, "/user", None).await?;
        let login = str_field(&value, "login").ok_or_else(|| {
            ProviderError::Api("GitHub /user response did not include a login".into())
        })?;
        let mut resolved = self.account.clone();
        resolved.handle = Some(login.to_owned());
        Ok(resolved)
    }

    async fn list_repositories(
        &self,
        cursor: Option<String>,
    ) -> Result<RepositoryPage, ProviderError> {
        let page = page_from_cursor(cursor.as_deref());
        let namespace = self
            .account
            .namespace
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        let (headers, text) = match namespace {
            Some(namespace) => {
                match self
                    .request_raw(Method::GET, &org_repos_path(namespace, page), None)
                    .await
                {
                    Ok(response) => response,
                    Err(ProviderError::NotFound(_)) => {
                        self.request_raw(Method::GET, &user_repos_path(namespace, page), None)
                            .await?
                    }
                    Err(error) => return Err(error),
                }
            }
            None => {
                self.request_raw(Method::GET, &user_authenticated_repos_path(page), None)
                    .await?
            }
        };

        let payload = parse_github_json(&text)?;
        let items = payload.as_array().ok_or_else(|| {
            ProviderError::Api("GitHub repository list response was not an array".into())
        })?;
        let repositories = items
            .iter()
            .filter_map(|item| parse_github_repo(item, &self.account))
            .collect();
        let link = headers.get("link").and_then(|value| value.to_str().ok());
        let has_next =
            link.is_some_and(link_has_next) || (link.is_none() && items.len() >= PER_PAGE as usize);
        let next_cursor = has_next.then(|| page.saturating_add(1).to_string());
        Ok(RepositoryPage {
            repositories,
            next_cursor,
        })
    }

    async fn get_repository(&self, external_id: &str) -> Result<RemoteRepository, ProviderError> {
        let path = repository_api_path(external_id, self.account.namespace.as_deref());
        let value = self.request_value(Method::GET, &path, None).await?;
        parse_github_repo(&value, &self.account).ok_or_else(|| {
            ProviderError::Api("GitHub repository response was missing an identifier".into())
        })
    }

    async fn create_repository(
        &self,
        request: CreateRepositoryRequest,
    ) -> Result<RemoteRepository, ProviderError> {
        let namespace = request
            .namespace
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                self.account
                    .namespace
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            });
        let path = create_repository_path(namespace, self.account.handle.as_deref());
        let body = create_repository_body(&request);
        let value = self.request_value(Method::POST, &path, Some(&body)).await?;
        if let Some(repository) = parse_github_repo(&value, &self.account) {
            return Ok(repository);
        }
        let owner = namespace
            .or(self.account.handle.as_deref())
            .unwrap_or("")
            .trim();
        let full_name = if owner.is_empty() {
            request.name.clone()
        } else {
            format!("{owner}/{}", request.name)
        };
        let clone_url = format!("https://github.com/{full_name}.git");
        Ok(RemoteRepository {
            account_id: self.account.id.clone(),
            provider: ProviderKind::GitHub,
            external_id: full_name,
            namespace: owner.to_owned(),
            name: request.name,
            clone_url: clone_url.clone(),
            push_url: clone_url,
            description: request.description,
            private: request.private,
            default_branch: request.default_branch,
        })
    }

    async fn get_remote_urls(&self, external_id: &str) -> Result<(String, String), ProviderError> {
        let repository = self.get_repository(external_id).await?;
        Ok((repository.clone_url, repository.push_url))
    }
}

fn github_api_url(path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        path.to_owned()
    } else if path.starts_with('/') {
        format!("{GITHUB_API_BASE}{path}")
    } else {
        format!("{GITHUB_API_BASE}/{path}")
    }
}

fn page_from_cursor(cursor: Option<&str>) -> u32 {
    cursor
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|page| *page >= 1)
        .unwrap_or(1)
}

fn org_repos_path(namespace: &str, page: u32) -> String {
    format!("/orgs/{namespace}/repos?per_page={PER_PAGE}&page={page}")
}

fn user_repos_path(namespace: &str, page: u32) -> String {
    format!("/users/{namespace}/repos?per_page={PER_PAGE}&page={page}")
}

fn user_authenticated_repos_path(page: u32) -> String {
    format!("/user/repos?per_page={PER_PAGE}&page={page}")
}

fn create_repository_path(namespace: Option<&str>, handle: Option<&str>) -> String {
    match namespace.map(str::trim).filter(|value| !value.is_empty()) {
        Some(namespace)
            if handle
                .map(str::trim)
                .is_some_and(|handle| handle.eq_ignore_ascii_case(namespace)) =>
        {
            "/user/repos".into()
        }
        Some(namespace) => format!("/orgs/{namespace}/repos"),
        None => "/user/repos".into(),
    }
}

fn repository_api_path(external_id: &str, namespace: Option<&str>) -> String {
    let id = external_id.trim().trim_matches('/');
    if id.contains('/') {
        format!("/repos/{id}")
    } else if !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()) {
        format!("/repositories/{id}")
    } else if let Some(namespace) = namespace.map(str::trim).filter(|value| !value.is_empty()) {
        format!("/repos/{namespace}/{id}")
    } else {
        format!("/repositories/{id}")
    }
}

fn create_repository_body(request: &CreateRepositoryRequest) -> Value {
    let mut body = json!({
        "name": request.name,
        "private": request.private,
    });
    if let Some(object) = body.as_object_mut() {
        if let Some(description) = request
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            object.insert("description".into(), Value::String(description.to_owned()));
        }
        if let Some(branch) = request
            .default_branch
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            object.insert("default_branch".into(), Value::String(branch.to_owned()));
        }
    }
    body
}

fn link_has_next(link: &str) -> bool {
    link.split(',')
        .any(|part| part.contains("rel=\"next\"") || part.contains("rel=next"))
}

fn parse_github_json(text: &str) -> Result<Value, ProviderError> {
    if text.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str(text)
        .map_err(|error| ProviderError::Api(format!("invalid GitHub response: {error}")))
}

fn str_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

fn parse_github_repo(value: &Value, account: &Account) -> Option<RemoteRepository> {
    if !value.is_object() {
        return None;
    }
    let id = value.get("id").and_then(|id| match id {
        Value::Number(number) => Some(number.to_string()),
        Value::String(text) => Some(text.clone()),
        _ => None,
    });
    let full_name = str_field(value, "full_name").map(|name| name.trim_matches('/').to_owned());
    let external_id = full_name
        .clone()
        .filter(|name| !name.is_empty())
        .or(id)
        .filter(|id| !id.is_empty())?;
    let repo_name = str_field(value, "name")
        .map(str::to_owned)
        .or_else(|| {
            full_name
                .as_deref()
                .and_then(|name| name.split_once('/').map(|(_, name)| name.to_owned()))
        })
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| external_id.clone());
    let owner_login = value
        .get("owner")
        .and_then(|owner| str_field(owner, "login"))
        .map(str::to_owned)
        .or_else(|| {
            full_name
                .as_deref()
                .and_then(|name| name.split_once('/').map(|(owner, _)| owner.to_owned()))
        })
        .or_else(|| {
            account
                .namespace
                .as_deref()
                .map(str::trim)
                .filter(|namespace| !namespace.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let clone_url = str_field(value, "clone_url")
        .map(str::to_owned)
        .or_else(|| {
            full_name
                .as_deref()
                .filter(|name| !name.is_empty())
                .map(|name| format!("https://github.com/{name}.git"))
        })
        .or_else(|| {
            str_field(value, "html_url").map(|url| {
                if url.ends_with(".git") {
                    url.to_owned()
                } else {
                    format!("{url}.git")
                }
            })
        })
        .unwrap_or_default();
    let push_url = str_field(value, "push_url")
        .map(str::to_owned)
        .unwrap_or_else(|| clone_url.clone());
    Some(RemoteRepository {
        account_id: account.id.clone(),
        provider: ProviderKind::GitHub,
        external_id,
        namespace: owner_login,
        name: repo_name,
        clone_url,
        push_url,
        description: str_field(value, "description").map(str::to_owned),
        private: value
            .get("private")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        default_branch: str_field(value, "default_branch").map(str::to_owned),
    })
}

fn extract_github_message(body: &str) -> String {
    let fallback = || {
        let text = body.trim();
        if text.is_empty() {
            String::new()
        } else {
            truncate(text, 300)
        }
    };
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return fallback();
    };
    let message = str_field(&value, "message").map(str::to_owned);
    let error_message = value
        .get("errors")
        .and_then(Value::as_array)
        .and_then(|errors| {
            errors.iter().find_map(|error| {
                error
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| error.as_str())
                    .map(str::to_owned)
            })
        });
    let combined = match (message, error_message) {
        (Some(message), Some(detail)) if message != detail => format!("{message}: {detail}"),
        (Some(message), _) => message,
        (None, Some(detail)) => detail,
        (None, None) => fallback(),
    };
    truncate(&combined, 300)
}

fn truncate(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_owned()
    } else {
        let mut out: String = text.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn map_github_error(status: StatusCode, headers: &HeaderMap, body: &str) -> ProviderError {
    let message = extract_github_message(body);
    let detail = if message.is_empty() {
        status.to_string()
    } else {
        message
    };
    let lower = body.to_ascii_lowercase();
    match status.as_u16() {
        401 => ProviderError::Auth(format!("GitHub authentication failed: {detail}")),
        403 => {
            let remaining_zero = headers
                .get("x-ratelimit-remaining")
                .and_then(|value| value.to_str().ok())
                == Some("0");
            let rate_limited = remaining_zero
                || headers.contains_key("retry-after")
                || lower.contains("rate limit")
                || lower.contains("abuse detection");
            if rate_limited {
                ProviderError::RateLimited(format!("GitHub rate limit reached: {detail}"))
            } else {
                ProviderError::Auth(format!("GitHub forbade the request: {detail}"))
            }
        }
        404 => ProviderError::NotFound(format!("GitHub resource not found: {detail}")),
        429 => ProviderError::RateLimited(format!("GitHub rate limit reached: {detail}")),
        422 if lower.contains("already_exists") || lower.contains("already exists") => {
            ProviderError::Api(format!("GitHub repository already exists: {detail}"))
        }
        422 => ProviderError::Api(format!("GitHub rejected the request: {detail}")),
        _ => ProviderError::Api(format!("GitHub API error {}: {detail}", status.as_u16())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(namespace: Option<&str>) -> Account {
        Account {
            id: "gh".into(),
            provider: ProviderKind::GitHub,
            namespace: namespace.map(str::to_owned),
            handle: Some("alice".into()),
            credential_ref: None,
        }
    }

    #[test]
    fn cursors_are_page_numbers() {
        assert_eq!(page_from_cursor(None), 1);
        assert_eq!(page_from_cursor(Some("3")), 3);
        assert_eq!(page_from_cursor(Some(" 2 ")), 2);
        assert_eq!(page_from_cursor(Some("0")), 1);
        assert_eq!(page_from_cursor(Some("nope")), 1);
    }

    #[test]
    fn list_paths_use_org_user_and_authenticated_endpoints() {
        assert_eq!(
            org_repos_path("acme", 2),
            "/orgs/acme/repos?per_page=100&page=2"
        );
        assert_eq!(
            user_repos_path("acme", 4),
            "/users/acme/repos?per_page=100&page=4"
        );
        assert_eq!(
            user_authenticated_repos_path(1),
            "/user/repos?per_page=100&page=1"
        );
        assert_eq!(github_api_url("/user"), "https://api.github.com/user");
    }

    #[test]
    fn repository_lookup_paths_accept_names_dids_and_ids() {
        assert_eq!(repository_api_path("alice/core", None), "/repos/alice/core");
        assert_eq!(repository_api_path("42", None), "/repositories/42");
        assert_eq!(
            repository_api_path("core", Some("alice")),
            "/repos/alice/core"
        );
        assert_eq!(
            repository_api_path("  /alice/core/  ", None),
            "/repos/alice/core"
        );
    }

    #[test]
    fn create_path_prefers_user_repo_for_personal_accounts() {
        assert_eq!(create_repository_path(None, Some("alice")), "/user/repos");
        assert_eq!(
            create_repository_path(Some("alice"), Some("alice")),
            "/user/repos"
        );
        assert_eq!(
            create_repository_path(Some("acme"), Some("alice")),
            "/orgs/acme/repos"
        );
    }

    #[test]
    fn create_body_includes_optional_fields_only_when_present() {
        let request = CreateRepositoryRequest {
            name: "forge".into(),
            namespace: None,
            description: Some(" A forge ".into()),
            private: true,
            default_branch: Some("main".into()),
        };
        let body = create_repository_body(&request);
        assert_eq!(body["name"], "forge");
        assert_eq!(body["private"], true);
        assert_eq!(body["description"], "A forge");
        assert_eq!(body["default_branch"], "main");

        let minimal = CreateRepositoryRequest {
            name: "bare".into(),
            namespace: None,
            description: None,
            private: false,
            default_branch: None,
        };
        let body = create_repository_body(&minimal);
        assert!(body.get("description").is_none());
        assert!(body.get("default_branch").is_none());
    }

    #[test]
    fn parses_next_link_and_page_fallback() {
        let next = r#"<https://api.github.com/orgs/acme/repos?page=2>; rel="next", <https://api.github.com/orgs/acme/repos?page=5>; rel="last""#;
        let last = r#"<https://api.github.com/orgs/acme/repos?page=1>; rel="prev""#;
        assert!(link_has_next(next));
        assert!(!link_has_next(last));
    }

    #[test]
    fn parses_repository_payload_with_fallbacks() {
        let github = account(Some("acme"));
        let value = json!({
            "id": 123,
            "full_name": "acme/core",
            "name": "core",
            "owner": { "login": "acme" },
            "description": "A git forge",
            "private": true,
            "default_branch": "main",
            "clone_url": "https://github.com/acme/core.git"
        });
        let repo = parse_github_repo(&value, &github).expect("repo parses");
        assert_eq!(repo.external_id, "acme/core");
        assert_eq!(repo.namespace, "acme");
        assert_eq!(repo.name, "core");
        assert_eq!(repo.clone_url, "https://github.com/acme/core.git");
        assert_eq!(repo.push_url, repo.clone_url);
        assert_eq!(repo.description.as_deref(), Some("A git forge"));
        assert!(repo.private);
        assert_eq!(repo.default_branch.as_deref(), Some("main"));

        let sparse = json!({ "id": 7, "full_name": "alice/bare" });
        let repo = parse_github_repo(&sparse, &account(None)).expect("sparse repo parses");
        assert_eq!(repo.external_id, "alice/bare");
        assert_eq!(repo.namespace, "alice");
        assert_eq!(repo.name, "bare");
        assert_eq!(repo.clone_url, "https://github.com/alice/bare.git");
        assert!(parse_github_repo(&json!({ "name": "no-id" }), &account(None)).is_none());
    }

    #[test]
    fn error_statuses_map_to_provider_variants() {
        let empty = HeaderMap::new();
        assert!(matches!(
            map_github_error(
                StatusCode::UNAUTHORIZED,
                &empty,
                r#"{"message":"Bad credentials"}"#
            ),
            ProviderError::Auth(_)
        ));
        assert!(matches!(
            map_github_error(StatusCode::FORBIDDEN, &empty, r#"{"message":"Forbidden"}"#),
            ProviderError::Auth(_)
        ));
        let mut limited = HeaderMap::new();
        limited.insert("x-ratelimit-remaining", "0".parse().unwrap());
        assert!(matches!(
            map_github_error(
                StatusCode::FORBIDDEN,
                &limited,
                r#"{"message":"Forbidden"}"#
            ),
            ProviderError::RateLimited(_)
        ));
        assert!(matches!(
            map_github_error(
                StatusCode::TOO_MANY_REQUESTS,
                &empty,
                r#"{"message":"slow down"}"#
            ),
            ProviderError::RateLimited(_)
        ));
        assert!(matches!(
            map_github_error(StatusCode::NOT_FOUND, &empty, r#"{"message":"Not Found"}"#),
            ProviderError::NotFound(_)
        ));
        let exists = map_github_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            &empty,
            r#"{"message":"Validation Failed","errors":[{"code":"already_exists","message":"Repository creation failed"}]}"#,
        );
        assert!(
            matches!(exists, ProviderError::Api(message) if message.contains("already exists"))
        );
        assert!(matches!(
            map_github_error(StatusCode::INTERNAL_SERVER_ERROR, &empty, "boom"),
            ProviderError::Api(_)
        ));
    }
}
