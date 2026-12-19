# ritlay implementation contract (v0.1.0)

Workspace crates and ownership:

- `crates/relay-core` — already implemented: domain, config, planner, ports.
- `crates/relay-git` — `GitTransport` wrapper around Git CLI.
- `crates/relay-store` — SQLite store via `rusqlite` (bundled).
- `crates/relay-providers` — GitHub REST + Tangled (via `tangled-sdk`) providers.
- `crates/relay-daemon` — sync engine, discovery, scheduler, IPC, `Service`.
- `crates/relay-cli` — binary `ritlay`, clap commands, JSON output, daemon lifecycle.

Project name is **ritlay** everywhere (paths, config dirs, DB, service binary).

## relay-git API

```rust
#[derive(Debug, Clone)]
pub struct GitTransport { /* timeout, max output */ }
impl GitTransport {
    pub fn new(operation_timeout: std::time::Duration) -> Self;
    pub async fn init_bare(&self, cache_dir: &std::path::Path) -> Result<(), GitError>;
    pub async fn fetch(&self, cache_dir: &std::path::Path, url: &str, namespace: &str) -> Result<(), GitError>;
    pub async fn list_refs(&self, cache_dir: &std::path::Path, namespace: &str, kind: relay_core::RefKind) -> Result<std::collections::BTreeMap<String,String>, GitError>;
    pub async fn is_ancestor(&self, cache_dir: &std::path::Path, older: &str, newer: &str) -> Result<bool, GitError>;
    pub async fn push_ref(&self, cache_dir: &std::path::Path, url: &str, oid: &str, remote_ref: &str, lease: Option<&str>) -> Result<(), GitError>;
    pub async fn ls_remote(&self, url: &str, remote_ref: &str) -> Result<Option<String>, GitError>;
}
```

`GitError` implements `std::error::Error + Display + Send + Sync`, has `pub fn is_network(&self) -> bool`.

Rules: never invoke a shell; `Command::arg` only; `GIT_TERMINAL_PROMPT=0`; timeout on every command (kill child); refspecs use `refs/ritlay/<namespace>/heads/*` and `refs/ritlay/<namespace>/tags/*`; `--prune --no-tags`; push never forces unless `lease` is `Some(old_oid)`, which uses `--force-with-lease=<remote_ref>:<old_oid>`; URLs redacted with `relay_core::ports::redact_url` in errors.

## relay-store API

`Store` wraps `rusqlite::Connection` in a `Mutex`, configures WAL, synchronous=FULL, foreign_keys=ON, busy_timeout=5000. All methods are synchronous and return `relay_core::Result<T>` (`RitlayError::Database` on SQL errors).

```rust
impl Store {
    pub fn open(path: &std::path::Path) -> relay_core::Result<Self>;
    pub fn open_in_memory() -> relay_core::Result<Self>;
    // accounts
    pub fn upsert_account(&self, account: &Account) -> relay_core::Result<()>;
    pub fn list_accounts(&self) -> relay_core::Result<Vec<Account>>;
    pub fn get_account(&self, id: &str) -> relay_core::Result<Option<Account>>;
    pub fn delete_account(&self, id: &str) -> relay_core::Result<()>;
    // repositories
    pub fn list_repositories(&self) -> relay_core::Result<Vec<Repository>>;
    pub fn get_repository(&self, name_or_id: &str) -> relay_core::Result<Option<Repository>>;
    pub fn find_repository_by_name(&self, name: &str) -> relay_core::Result<Option<Repository>>;
    pub fn create_repository(&self, name: &str, description: Option<&str>, visibility: Visibility, policy: &SyncPolicy) -> relay_core::Result<Repository>;
    pub fn update_repository_policy(&self, repo_id: &str, policy: &SyncPolicy) -> relay_core::Result<()>;
    pub fn set_repository_status(&self, repo_id: &str, status: &str, detail: Option<&str>, last_sync_at: Option<i64>) -> relay_core::Result<()>;
    pub fn delete_repository(&self, repo_id: &str) -> relay_core::Result<()>;
    // remotes
    pub fn upsert_remote(&self, repo_id: &str, remote: &RemoteRepository) -> relay_core::Result<()>;
    pub fn delete_remote(&self, repo_id: &str, account_id: &str) -> relay_core::Result<()>;
    pub fn find_repository_by_remote(&self, account_id: &str, external_id: &str) -> relay_core::Result<Option<Repository>>;
    pub fn reassign_remote(&self, from_repo_id: &str, to_repo_id: &str, account_id: &str) -> relay_core::Result<()>;
    // snapshots
    pub fn get_snapshot(&self, repo_id: &str, left_account: &str, right_account: &str, kind: RefKind, ref_name: &str) -> relay_core::Result<Option<RefSnapshot>>;
    pub fn list_snapshots(&self, repo_id: &str, left_account: &str, right_account: &str) -> relay_core::Result<Vec<RefSnapshot>>;
    pub fn upsert_snapshot(&self, snapshot: &RefSnapshot) -> relay_core::Result<()>;
    pub fn delete_snapshot(&self, repo_id: &str, left_account: &str, right_account: &str, kind: RefKind, ref_name: &str) -> relay_core::Result<()>;
    // conflicts
    pub fn upsert_conflict(&self, conflict: &Conflict) -> relay_core::Result<()>; // open conflict for same repo/ref/accounts updated, not duplicated
    pub fn list_conflicts(&self, repo_id: Option<&str>, only_open: bool) -> relay_core::Result<Vec<Conflict>>;
    pub fn resolve_conflict(&self, conflict_id: &str, resolution: &str) -> relay_core::Result<()>;
    pub fn resolve_conflicts_for_ref(&self, repo_id: &str, left_account: &str, right_account: &str, kind: RefKind, ref_name: &str, resolution: &str) -> relay_core::Result<()>;
    // jobs
    pub fn enqueue_job(&self, kind: JobKind, repository_id: Option<&str>, account_id: Option<&str>, payload: &str, priority: i64) -> relay_core::Result<Job>;
    pub fn has_active_job(&self, kind: JobKind, repository_id: Option<&str>, account_id: Option<&str>) -> relay_core::Result<bool>;
    pub fn claim_next_job(&self, lease_secs: u64) -> relay_core::Result<Option<Job>>;
    pub fn complete_job(&self, job_id: &str) -> relay_core::Result<()>;
    pub fn fail_job(&self, job_id: &str, error: &str, retry_limit: u32, base_backoff_secs: u64) -> relay_core::Result<()>;
    pub fn get_job(&self, job_id: &str) -> relay_core::Result<Option<Job>>;
    pub fn list_jobs(&self, limit: usize) -> relay_core::Result<Vec<Job>>;
    pub fn retry_failed_jobs(&self) -> relay_core::Result<usize>;
    // runs/events/cursors
    pub fn record_sync_run(&self, repo_id: &str, status: &str, summary: &str) -> relay_core::Result<()>;
    pub fn record_event(&self, kind: &str, repo_id: Option<&str>, payload: &str) -> relay_core::Result<()>;
    pub fn get_cursor(&self, account_id: &str) -> relay_core::Result<Option<(Option<String>, i64)>>;
    pub fn set_cursor(&self, account_id: &str, cursor: Option<&str>) -> relay_core::Result<()>;
}
```

Jobs: queued/running/succeeded/failed/cancelled. `claim_next_job` atomically claims a queued due job or a running job whose lease expired, increments attempts, sets lease_expires_at. `fail_job`: backoff `base * 2^(attempts-1)` capped at 1h; if attempts >= retry_limit mark failed, else queued with next_attempt_at.

## relay-providers API

```rust
pub fn provider_for_account(account: &Account, timeout: std::time::Duration) -> Result<Arc<dyn GitProvider>, ProviderError>;
```
Implement `GitHubProvider` (reqwest REST, token via `resolve_credential(account.credential_ref, &["GITHUB_TOKEN","GH_TOKEN"])`, pagination, org/user fallback, repository creation) and `TangledProvider` using `tangled-sdk` 0.0.4 for handle/DID resolution, `org.tangled.repo.listRepos` discovery, and create repo via `repos().create()` if credentials available; otherwise return `Unsupported`. Never hardcode unverified endpoints outside SDK. `authenticate()` resolves account identity without printing secrets. Generic/GitLab/Forgejo return `Unsupported`.

## relay-daemon API

```rust
pub struct Service { pub store: Arc<Store>, pub config: Arc<Config>, pub paths: Paths, pub git: Arc<GitTransport>, /* paused */ }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncReport { pub repository: String, pub dry_run: bool, pub status: String, pub pushed: Vec<String>, pub conflicts: Vec<String>, pub planned: Vec<String>, pub detail: String }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryReport { pub account: String, pub discovered: usize, pub created: usize, pub linked: usize, pub detail: String }

impl Service {
    pub fn new(config: Config, paths: Paths) -> relay_core::Result<Arc<Self>>;
    pub fn paused(&self) -> bool;
    pub fn set_paused(&self, paused: bool);
    pub async fn discover_account(&self, account_id: &str) -> relay_core::Result<DiscoveryReport>;
    pub async fn discover_all(&self) -> relay_core::Result<Vec<DiscoveryReport>>;
    pub async fn sync_repository(&self, repository: &str, dry_run: bool) -> relay_core::Result<SyncReport>;
    pub async fn resolve_conflicts(&self, repository: &str, strategy: &str) -> relay_core::Result<SyncReport>; // strategy "left"|"right" or "github"|"tangled"
    pub async fn run_job(&self, job: &Job) -> relay_core::Result<()>;
    pub async fn process_queue_once(&self, max_concurrent: usize) -> relay_core::Result<usize>; // claims and runs up to N jobs, returns jobs executed
    pub async fn sync_blocking(&self, repository: &str, dry_run: bool) -> relay_core::Result<SyncReport>; // CLI helper
}
```
`SyncReport.status`: `synced`, `conflict`, `pending`, `offline`, `disabled`, `missing_remote`.
Branch/tag sync uses bare cache `paths.cache_dir()/{repo.id}.git`, namespaces by provider kind (`github`, `tangled`), snapshots 3-way, fast-forward only, push verification via `ls_remote`, no deletion, no automatic force push, visibility check (private repo never pushed to a remote marked public/unknown-non-private; Tangled private unknown => conflict/review). `dry_run` computes plan and does not push or write conflicts/snapshots; fetch into cache is allowed.
Discovery links a newly seen remote to an existing same-name logical repository only if histories share a commit/ancestor (or both have no branches); otherwise creates a separate logical repository named `<account-id>:<name>` so `repo link` can reassign it later.

IPC (Unix socket, length-prefixed 4-byte big-endian JSON, mode 0600 dir/socket):
```rust
pub mod ipc {
    pub async fn serve(service: Arc<Service>, paths: Paths, shutdown: Arc<tokio::sync::Notify>) -> relay_core::Result<()>;
    pub async fn call(socket: &std::path::Path, method: &str, params: serde_json::Value) -> relay_core::Result<serde_json::Value>;
}
```
Methods: `daemon.status` -> `{pid,running,paused,cache_dir,db_path}`, `daemon.pause`, `daemon.resume`, `daemon.shutdown` -> `{ok:true}`.

`run_daemon(config, paths)` in `relay-daemon::daemon` (or lib) runs scheduler loop: seeds discovery+sync jobs when due, tick every 5s, semaphore `max_concurrent_jobs`, graceful shutdown on sigint/sigterm and IPC shutdown.

## relay-cli API (binary `ritlay`)

Global `--config <path>` optional; uses `Paths::from_env()` (if `--config`, derive paths? simplest: override config path only file, keep data paths from env; tests use env XDG_*). Commands:
`init`, `account add <provider> [--id] [--namespace] [--handle] [--credential-ref]`, `account ls [--json]`, `account test [ID] [--json]`, `account remove ID`, `discover [--provider P] [--account ID] [--json]`, `repo ls [--unmapped] [--json]`, `repo get NAME [--json]`, `repo link NAME --account A --remote REMOTE_NAME`, `repo unlink NAME --provider P`, `sync [NAME] [--all] [--dry-run] [--json]`, `policy set NAME [--mode M] [--primary ACCOUNT] [--conflict-policy P] [--auto-create BOOL]`, `conflict ls [--json]`, `conflict inspect NAME [--json]`, `conflict resolve NAME --strategy left|right`, `job ls [--json]`, `job retry --failed`, `daemon run|start|stop|status|pause|resume [--json]`, `doctor [--json]`.
JSON output must be pure JSON on stdout. Human output concise tables.
