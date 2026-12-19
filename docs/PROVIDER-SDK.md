# Provider SDK

Providers implement `relay_core::ports::GitProvider` and are constructed with:

```rust
pub fn provider_for_account(
    account: &Account,
    timeout: Duration,
) -> Result<Arc<dyn GitProvider>, ProviderError>
```

## Accounts and credentials

An `Account` has `id`, `provider` (`ProviderKind`), optional `namespace`, `handle`, and
`credential_ref`. Credentials are never persisted in config or SQLite; they are
resolved at call time by `relay_core::ports::resolve_credential(credential_ref, defaults)`:

- `env:VAR_NAME` reads that environment variable.
- `keyring:name` reads `RITLAY_KEYRING_<NAME>` in v0.1; OS keyring integration is a
  known deferred limit.

GitHub defaults to `GITHUB_TOKEN` then `GH_TOKEN` when no credential ref is set.

## Supported providers

- **GitHub** (`github`) — REST API with pagination, user/org namespace fallback,
  repository discovery and creation, private repositories. `authenticate()` resolves
  the account identity without printing secrets.
- **Tangled** (`tangled`) — implemented via `tangled-sdk` 0.0.4: handle/DID resolution,
  discovery through `org.tangled.repo.listRepos`, and repo creation via
  `repos().create()` when credentials exist. No unverified endpoints are hardcoded.
  Private visibility information is unknown, so sync treats private Tangled targets as
  review/conflict rather than automatic push.
- **GitLab**, **Forgejo**, **Generic** — registered kinds but return `Unsupported` in
  v0.1.

## `GitProvider` surface

```rust
fn kind(&self) -> ProviderKind;
fn capabilities(&self) -> ProviderCapabilities;
async fn authenticate(&self) -> Result<Account, ProviderError>;
async fn list_repositories(&self, cursor: Option<String>)
    -> Result<RepositoryPage, ProviderError>;
async fn get_repository(&self, external_id: &str)
    -> Result<RemoteRepository, ProviderError>;
async fn create_repository(&self, request: CreateRepositoryRequest)
    -> Result<RemoteRepository, ProviderError>;
async fn get_remote_urls(&self, external_id: &str)
    -> Result<(String, String), ProviderError>;
```

`ProviderError` carries `is_network()` for retry/offline classification. URLs in
errors must be passed through `redact_url`.

## Testing an account

`ritlay account test [ID] [--json]` builds the provider with
`network.connect_timeout_secs` and calls `authenticate()`, exiting non-zero if any
selected account fails. JSON output contains no secret material.
