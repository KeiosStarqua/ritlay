use relay_core::error::Result;
use relay_core::{
    Account, Conflict, ConflictPolicy, Job, JobKind, JobStatus, ProviderKind, RefKind, RefSnapshot,
    RemoteRepository, Repository, RitlayError, SyncMode, SyncPolicy, Visibility, new_id, now_unix,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::path::Path;
use std::sync::Mutex;

pub struct Store {
    conn: Mutex<Connection>,
}

fn db_err<E: std::fmt::Display>(e: E) -> RitlayError {
    RitlayError::Database(e.to_string())
}

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    r#"
CREATE TABLE accounts (
    id TEXT PRIMARY KEY,
    provider TEXT NOT NULL,
    namespace TEXT,
    handle TEXT,
    credential_ref TEXT
);

CREATE TABLE repositories (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    description TEXT,
    visibility TEXT NOT NULL,
    mode TEXT NOT NULL,
    primary_account TEXT,
    conflict_policy TEXT NOT NULL,
    sync_branches INTEGER NOT NULL,
    sync_tags INTEGER NOT NULL,
    sync_lfs INTEGER NOT NULL,
    auto_create INTEGER NOT NULL,
    auto_delete INTEGER NOT NULL,
    allow_force_push INTEGER NOT NULL,
    status TEXT NOT NULL,
    status_detail TEXT,
    last_sync_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);

CREATE TABLE remote_repositories (
    repo_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    provider TEXT NOT NULL,
    external_id TEXT NOT NULL,
    namespace TEXT NOT NULL,
    name TEXT NOT NULL,
    clone_url TEXT NOT NULL,
    push_url TEXT NOT NULL,
    description TEXT,
    private INTEGER NOT NULL DEFAULT 0,
    default_branch TEXT,
    PRIMARY KEY (repo_id, account_id),
    UNIQUE (account_id, external_id)
);

CREATE TABLE ref_snapshots (
    repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    left_account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    right_account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    ref_kind TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    left_oid TEXT,
    right_oid TEXT,
    last_synced_oid TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (repository_id, left_account_id, right_account_id, ref_kind, ref_name)
);

CREATE TABLE conflicts (
    id TEXT PRIMARY KEY,
    repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    ref_kind TEXT NOT NULL,
    ref_name TEXT NOT NULL,
    left_account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    right_account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    left_oid TEXT,
    right_oid TEXT,
    last_synced_oid TEXT,
    reason TEXT NOT NULL,
    status TEXT NOT NULL,
    resolution TEXT,
    created_at INTEGER NOT NULL,
    resolved_at INTEGER
);
CREATE UNIQUE INDEX conflicts_one_open ON conflicts(repository_id, left_account_id, right_account_id, ref_kind, ref_name) WHERE status = 'open';

CREATE TABLE jobs (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    repository_id TEXT REFERENCES repositories(id) ON DELETE CASCADE,
    account_id TEXT REFERENCES accounts(id) ON DELETE CASCADE,
    status TEXT NOT NULL,
    priority INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    payload TEXT NOT NULL,
    last_error TEXT,
    next_attempt_at INTEGER,
    lease_expires_at INTEGER,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX jobs_due ON jobs(status, next_attempt_at, lease_expires_at);

CREATE TABLE sync_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repository_id TEXT NOT NULL REFERENCES repositories(id) ON DELETE CASCADE,
    status TEXT NOT NULL,
    summary TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    repository_id TEXT REFERENCES repositories(id) ON DELETE CASCADE,
    payload TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE provider_cursors (
    account_id TEXT PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
    cursor TEXT,
    updated_at INTEGER NOT NULL
);
"#,
)];

fn configure(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;
         PRAGMA busy_timeout = 5000;",
    )
    .map_err(db_err)
}

fn migrate(conn: &Connection) -> Result<()> {
    let current: i64 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(db_err)?;
    for (version, sql) in MIGRATIONS {
        if *version > current {
            conn.execute_batch(sql).map_err(db_err)?;
            conn.execute_batch(&format!("PRAGMA user_version = {version};"))
                .map_err(db_err)?;
        }
    }
    Ok(())
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path).map_err(db_err)?;
        Self::init(conn)
    }

    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self> {
        configure(&conn)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        f(&conn)
    }
}

fn parse_provider(s: &str) -> ProviderKind {
    s.parse().unwrap_or(ProviderKind::Generic)
}

fn parse_visibility(s: &str) -> Visibility {
    s.parse().unwrap_or_default()
}

fn parse_sync_mode(s: &str) -> SyncMode {
    s.parse().unwrap_or_default()
}

fn parse_conflict_policy(s: &str) -> ConflictPolicy {
    s.parse().unwrap_or_default()
}

fn parse_ref_kind(s: &str) -> RefKind {
    match s {
        "tag" => RefKind::Tag,
        _ => RefKind::Branch,
    }
}

fn parse_job_kind(s: &str) -> JobKind {
    s.parse().unwrap_or(JobKind::Sync)
}

fn parse_job_status(s: &str) -> JobStatus {
    s.parse().unwrap_or(JobStatus::Queued)
}

fn row_to_account(row: &rusqlite::Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        provider: parse_provider(&row.get::<_, String>(1)?),
        namespace: row.get(2)?,
        handle: row.get(3)?,
        credential_ref: row.get(4)?,
    })
}

fn row_to_repository(row: &rusqlite::Row<'_>) -> rusqlite::Result<Repository> {
    Ok(Repository {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        visibility: parse_visibility(&row.get::<_, String>(3)?),
        remotes: Vec::new(),
        policy: SyncPolicy {
            mode: parse_sync_mode(&row.get::<_, String>(4)?),
            primary_account: row.get(5)?,
            conflict_policy: parse_conflict_policy(&row.get::<_, String>(6)?),
            sync_branches: row.get::<_, i64>(7)? != 0,
            sync_tags: row.get::<_, i64>(8)? != 0,
            sync_lfs: row.get::<_, i64>(9)? != 0,
            auto_create: row.get::<_, i64>(10)? != 0,
            auto_delete: row.get::<_, i64>(11)? != 0,
            allow_force_push: row.get::<_, i64>(12)? != 0,
        },
        status: row.get(13)?,
        status_detail: row.get(14)?,
        last_sync_at: row.get(15)?,
    })
}

const REPO_COLUMNS: &str = "id, name, description, visibility, mode, primary_account, \
    conflict_policy, sync_branches, sync_tags, sync_lfs, auto_create, auto_delete, \
    allow_force_push, status, status_detail, last_sync_at";

fn row_to_remote(row: &rusqlite::Row<'_>) -> rusqlite::Result<RemoteRepository> {
    Ok(RemoteRepository {
        account_id: row.get(0)?,
        provider: parse_provider(&row.get::<_, String>(1)?),
        external_id: row.get(2)?,
        namespace: row.get(3)?,
        name: row.get(4)?,
        clone_url: row.get(5)?,
        push_url: row.get(6)?,
        description: row.get(7)?,
        private: row.get::<_, i64>(8)? != 0,
        default_branch: row.get(9)?,
    })
}

const REMOTE_COLUMNS: &str = "account_id, provider, external_id, namespace, name, clone_url, push_url, description, private, default_branch";

fn row_to_snapshot(row: &rusqlite::Row<'_>) -> rusqlite::Result<RefSnapshot> {
    Ok(RefSnapshot {
        repository_id: row.get(0)?,
        left_account_id: row.get(1)?,
        right_account_id: row.get(2)?,
        ref_kind: parse_ref_kind(&row.get::<_, String>(3)?),
        ref_name: row.get(4)?,
        left_oid: row.get(5)?,
        right_oid: row.get(6)?,
        last_synced_oid: row.get(7)?,
        updated_at: row.get(8)?,
    })
}

const SNAPSHOT_COLUMNS: &str = "repository_id, left_account_id, right_account_id, ref_kind, \
    ref_name, left_oid, right_oid, last_synced_oid, updated_at";

fn row_to_conflict(row: &rusqlite::Row<'_>) -> rusqlite::Result<Conflict> {
    Ok(Conflict {
        id: row.get(0)?,
        repository_id: row.get(1)?,
        ref_kind: parse_ref_kind(&row.get::<_, String>(2)?),
        ref_name: row.get(3)?,
        left_account_id: row.get(4)?,
        right_account_id: row.get(5)?,
        left_oid: row.get(6)?,
        right_oid: row.get(7)?,
        last_synced_oid: row.get(8)?,
        reason: row.get(9)?,
        status: row.get(10)?,
        resolution: row.get(11)?,
        created_at: row.get(12)?,
        resolved_at: row.get(13)?,
    })
}

const CONFLICT_COLUMNS: &str = "id, repository_id, ref_kind, ref_name, left_account_id, \
    right_account_id, left_oid, right_oid, last_synced_oid, reason, status, resolution, \
    created_at, resolved_at";

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    Ok(Job {
        id: row.get(0)?,
        kind: parse_job_kind(&row.get::<_, String>(1)?),
        repository_id: row.get(2)?,
        account_id: row.get(3)?,
        status: parse_job_status(&row.get::<_, String>(4)?),
        priority: row.get(5)?,
        attempts: row.get(6)?,
        payload: row.get(7)?,
        last_error: row.get(8)?,
        next_attempt_at: row.get(9)?,
        lease_expires_at: row.get(10)?,
        created_at: row.get(11)?,
        updated_at: row.get(12)?,
    })
}

const JOB_COLUMNS: &str = "id, kind, repository_id, account_id, status, priority, attempts, \
    payload, last_error, next_attempt_at, lease_expires_at, created_at, updated_at";

fn load_remotes(conn: &Connection, repo_id: &str) -> Result<Vec<RemoteRepository>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {REMOTE_COLUMNS} FROM remote_repositories WHERE repo_id = ?1 ORDER BY account_id"
        ))
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![repo_id], row_to_remote)
        .map_err(db_err)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
}

fn load_repository(conn: &Connection, row: Repository) -> Result<Repository> {
    let mut repo = row;
    repo.remotes = load_remotes(conn, &repo.id)?;
    Ok(repo)
}

impl Store {
    // accounts
    pub fn upsert_account(&self, account: &Account) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO accounts (id, provider, namespace, handle, credential_ref)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(id) DO UPDATE SET
                    provider = excluded.provider,
                    namespace = excluded.namespace,
                    handle = excluded.handle,
                    credential_ref = excluded.credential_ref",
                params![
                    account.id,
                    account.provider.as_str(),
                    account.namespace,
                    account.handle,
                    account.credential_ref,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn list_accounts(&self) -> Result<Vec<Account>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare("SELECT id, provider, namespace, handle, credential_ref FROM accounts ORDER BY id")
                .map_err(db_err)?;
            let rows = stmt.query_map([], row_to_account).map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })
    }

    pub fn get_account(&self, id: &str) -> Result<Option<Account>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, provider, namespace, handle, credential_ref FROM accounts WHERE id = ?1",
                params![id],
                row_to_account,
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn delete_account(&self, id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM accounts WHERE id = ?1", params![id])
                .map_err(db_err)?;
            Ok(())
        })
    }

    // repositories
    pub fn list_repositories(&self) -> Result<Vec<Repository>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {REPO_COLUMNS} FROM repositories ORDER BY name"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map([], row_to_repository)
                .map_err(db_err)?
                .collect::<rusqlite::Result<Vec<_>>>()
                .map_err(db_err)?;
            rows.into_iter()
                .map(|repo| load_repository(conn, repo))
                .collect()
        })
    }

    pub fn get_repository(&self, name_or_id: &str) -> Result<Option<Repository>> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!(
                        "SELECT {REPO_COLUMNS} FROM repositories WHERE id = ?1 OR name = ?1
                         ORDER BY (id = ?1) DESC LIMIT 1"
                    ),
                    params![name_or_id],
                    row_to_repository,
                )
                .optional()
                .map_err(db_err)?;
            match row {
                Some(repo) => load_repository(conn, repo).map(Some),
                None => Ok(None),
            }
        })
    }

    pub fn find_repository_by_name(&self, name: &str) -> Result<Option<Repository>> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!("SELECT {REPO_COLUMNS} FROM repositories WHERE name = ?1"),
                    params![name],
                    row_to_repository,
                )
                .optional()
                .map_err(db_err)?;
            match row {
                Some(repo) => load_repository(conn, repo).map(Some),
                None => Ok(None),
            }
        })
    }

    pub fn create_repository(
        &self,
        name: &str,
        description: Option<&str>,
        visibility: Visibility,
        policy: &SyncPolicy,
    ) -> Result<Repository> {
        self.with_conn(|conn| {
            if conn
                .query_row(
                    "SELECT 1 FROM repositories WHERE name = ?1",
                    params![name],
                    |_| Ok(()),
                )
                .optional()
                .map_err(db_err)?
                .is_some()
            {
                return Err(RitlayError::Conflict(format!(
                    "repository already exists: {name}"
                )));
            }
            let id = new_id();
            let now = now_unix();
            conn.execute(
                "INSERT INTO repositories (id, name, description, visibility, mode, primary_account,
                    conflict_policy, sync_branches, sync_tags, sync_lfs, auto_create, auto_delete,
                    allow_force_push, status, status_detail, last_sync_at, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 'pending', NULL, NULL, ?14, ?14)",
                params![
                    id,
                    name,
                    description,
                    visibility.as_str(),
                    policy.mode.as_str(),
                    policy.primary_account,
                    policy.conflict_policy.as_str(),
                    policy.sync_branches as i64,
                    policy.sync_tags as i64,
                    policy.sync_lfs as i64,
                    policy.auto_create as i64,
                    policy.auto_delete as i64,
                    policy.allow_force_push as i64,
                    now,
                ],
            )
            .map_err(|e| match e {
                rusqlite::Error::SqliteFailure(
                    rusqlite::ffi::Error {
                        code: rusqlite::ErrorCode::ConstraintViolation,
                        ..
                    },
                    _,
                ) => RitlayError::Conflict(format!("repository already exists: {name}")),
                other => RitlayError::Database(other.to_string()),
            })?;
            Ok(Repository {
                id,
                name: name.to_string(),
                description: description.map(str::to_string),
                visibility,
                remotes: Vec::new(),
                policy: policy.clone(),
                status: "pending".to_string(),
                status_detail: None,
                last_sync_at: None,
            })
        })
    }

    pub fn update_repository_policy(&self, repo_id: &str, policy: &SyncPolicy) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE repositories SET mode = ?2, primary_account = ?3, conflict_policy = ?4,
                    sync_branches = ?5, sync_tags = ?6, sync_lfs = ?7, auto_create = ?8,
                    auto_delete = ?9, allow_force_push = ?10, updated_at = ?11
                 WHERE id = ?1",
                params![
                    repo_id,
                    policy.mode.as_str(),
                    policy.primary_account,
                    policy.conflict_policy.as_str(),
                    policy.sync_branches as i64,
                    policy.sync_tags as i64,
                    policy.sync_lfs as i64,
                    policy.auto_create as i64,
                    policy.auto_delete as i64,
                    policy.allow_force_push as i64,
                    now_unix(),
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn set_repository_status(
        &self,
        repo_id: &str,
        status: &str,
        detail: Option<&str>,
        last_sync_at: Option<i64>,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE repositories SET status = ?2, status_detail = ?3,
                    last_sync_at = COALESCE(?4, last_sync_at), updated_at = ?5
                 WHERE id = ?1",
                params![repo_id, status, detail, last_sync_at, now_unix()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn delete_repository(&self, repo_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM repositories WHERE id = ?1", params![repo_id])
                .map_err(db_err)?;
            Ok(())
        })
    }

    // remotes
    pub fn upsert_remote(&self, repo_id: &str, remote: &RemoteRepository) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO remote_repositories (repo_id, account_id, provider, external_id,
                    namespace, name, clone_url, push_url, description, private, default_branch)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
                 ON CONFLICT(repo_id, account_id) DO UPDATE SET
                    provider = excluded.provider,
                    external_id = excluded.external_id,
                    namespace = excluded.namespace,
                    name = excluded.name,
                    clone_url = excluded.clone_url,
                    push_url = excluded.push_url,
                    description = excluded.description,
                    private = excluded.private,
                    default_branch = excluded.default_branch",
                params![
                    repo_id,
                    remote.account_id,
                    remote.provider.as_str(),
                    remote.external_id,
                    remote.namespace,
                    remote.name,
                    remote.clone_url,
                    remote.push_url,
                    remote.description,
                    remote.private as i64,
                    remote.default_branch,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn delete_remote(&self, repo_id: &str, account_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM remote_repositories WHERE repo_id = ?1 AND account_id = ?2",
                params![repo_id, account_id],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn find_repository_by_remote(
        &self,
        account_id: &str,
        external_id: &str,
    ) -> Result<Option<Repository>> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!(
                        "SELECT {REPO_COLUMNS} FROM repositories
                         WHERE id IN (
                            SELECT repo_id FROM remote_repositories
                            WHERE account_id = ?1 AND external_id = ?2
                         ) LIMIT 1"
                    ),
                    params![account_id, external_id],
                    row_to_repository,
                )
                .optional()
                .map_err(db_err)?;
            match row {
                Some(repo) => load_repository(conn, repo).map(Some),
                None => Ok(None),
            }
        })
    }

    pub fn reassign_remote(
        &self,
        from_repo_id: &str,
        to_repo_id: &str,
        account_id: &str,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE remote_repositories SET repo_id = ?2
                 WHERE repo_id = ?1 AND account_id = ?3",
                params![from_repo_id, to_repo_id, account_id],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    // snapshots
    pub fn get_snapshot(
        &self,
        repo_id: &str,
        left_account: &str,
        right_account: &str,
        kind: RefKind,
        ref_name: &str,
    ) -> Result<Option<RefSnapshot>> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!(
                    "SELECT {SNAPSHOT_COLUMNS} FROM ref_snapshots
                     WHERE repository_id = ?1 AND left_account_id = ?2 AND right_account_id = ?3
                       AND ref_kind = ?4 AND ref_name = ?5"
                ),
                params![
                    repo_id,
                    left_account,
                    right_account,
                    kind.as_str(),
                    ref_name
                ],
                row_to_snapshot,
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn list_snapshots(
        &self,
        repo_id: &str,
        left_account: &str,
        right_account: &str,
    ) -> Result<Vec<RefSnapshot>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {SNAPSHOT_COLUMNS} FROM ref_snapshots
                     WHERE repository_id = ?1 AND left_account_id = ?2 AND right_account_id = ?3
                     ORDER BY ref_kind, ref_name"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(
                    params![repo_id, left_account, right_account],
                    row_to_snapshot,
                )
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })
    }

    pub fn upsert_snapshot(&self, snapshot: &RefSnapshot) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO ref_snapshots (repository_id, left_account_id, right_account_id,
                    ref_kind, ref_name, left_oid, right_oid, last_synced_oid, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                 ON CONFLICT(repository_id, left_account_id, right_account_id, ref_kind, ref_name)
                 DO UPDATE SET
                    left_oid = excluded.left_oid,
                    right_oid = excluded.right_oid,
                    last_synced_oid = excluded.last_synced_oid,
                    updated_at = excluded.updated_at",
                params![
                    snapshot.repository_id,
                    snapshot.left_account_id,
                    snapshot.right_account_id,
                    snapshot.ref_kind.as_str(),
                    snapshot.ref_name,
                    snapshot.left_oid,
                    snapshot.right_oid,
                    snapshot.last_synced_oid,
                    snapshot.updated_at,
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn delete_snapshot(
        &self,
        repo_id: &str,
        left_account: &str,
        right_account: &str,
        kind: RefKind,
        ref_name: &str,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "DELETE FROM ref_snapshots
                 WHERE repository_id = ?1 AND left_account_id = ?2 AND right_account_id = ?3
                   AND ref_kind = ?4 AND ref_name = ?5",
                params![
                    repo_id,
                    left_account,
                    right_account,
                    kind.as_str(),
                    ref_name
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    // conflicts
    pub fn upsert_conflict(&self, conflict: &Conflict) -> Result<()> {
        self.with_conn(|conn| {
            let existing_id: Option<String> = conn
                .query_row(
                    "SELECT id FROM conflicts
                     WHERE repository_id = ?1 AND left_account_id = ?2 AND right_account_id = ?3
                       AND ref_kind = ?4 AND ref_name = ?5 AND status = 'open'
                     ORDER BY created_at LIMIT 1",
                    params![
                        conflict.repository_id,
                        conflict.left_account_id,
                        conflict.right_account_id,
                        conflict.ref_kind.as_str(),
                        conflict.ref_name,
                    ],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            match existing_id {
                Some(id) => {
                    conn.execute(
                        "UPDATE conflicts SET left_oid = ?2, right_oid = ?3,
                            last_synced_oid = ?4, reason = ?5, status = ?6, resolution = ?7,
                            resolved_at = ?8
                         WHERE id = ?1",
                        params![
                            id,
                            conflict.left_oid,
                            conflict.right_oid,
                            conflict.last_synced_oid,
                            conflict.reason,
                            conflict.status,
                            conflict.resolution,
                            conflict.resolved_at,
                        ],
                    )
                    .map_err(db_err)?;
                }
                None => {
                    conn.execute(
                        "INSERT INTO conflicts (id, repository_id, ref_kind, ref_name,
                            left_account_id, right_account_id, left_oid, right_oid,
                            last_synced_oid, reason, status, resolution, created_at, resolved_at)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                        params![
                            conflict.id,
                            conflict.repository_id,
                            conflict.ref_kind.as_str(),
                            conflict.ref_name,
                            conflict.left_account_id,
                            conflict.right_account_id,
                            conflict.left_oid,
                            conflict.right_oid,
                            conflict.last_synced_oid,
                            conflict.reason,
                            conflict.status,
                            conflict.resolution,
                            conflict.created_at,
                            conflict.resolved_at,
                        ],
                    )
                    .map_err(db_err)?;
                }
            }
            Ok(())
        })
    }

    pub fn list_conflicts(&self, repo_id: Option<&str>, only_open: bool) -> Result<Vec<Conflict>> {
        self.with_conn(|conn| {
            let mut sql = format!("SELECT {CONFLICT_COLUMNS} FROM conflicts WHERE 1 = 1");
            let mut values: Vec<String> = Vec::new();
            let mut clauses = Vec::new();
            if let Some(repo) = repo_id {
                values.push(repo.to_string());
                clauses.push(format!("repository_id = ?{}", values.len()));
            }
            if only_open {
                clauses.push("status = 'open'".to_string());
            }
            for clause in clauses {
                sql.push_str(" AND ");
                sql.push_str(&clause);
            }
            sql.push_str(" ORDER BY created_at DESC, id");
            let mut stmt = conn.prepare(&sql).map_err(db_err)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(values.iter()), row_to_conflict)
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })
    }

    pub fn resolve_conflict(&self, conflict_id: &str, resolution: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE conflicts SET status = 'resolved', resolution = ?2, resolved_at = ?3
                 WHERE id = ?1",
                params![conflict_id, resolution, now_unix()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn resolve_conflicts_for_ref(
        &self,
        repo_id: &str,
        left_account: &str,
        right_account: &str,
        kind: RefKind,
        ref_name: &str,
        resolution: &str,
    ) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE conflicts SET status = 'resolved', resolution = ?6, resolved_at = ?7
                 WHERE repository_id = ?1 AND left_account_id = ?2 AND right_account_id = ?3
                   AND ref_kind = ?4 AND ref_name = ?5 AND status = 'open'",
                params![
                    repo_id,
                    left_account,
                    right_account,
                    kind.as_str(),
                    ref_name,
                    resolution,
                    now_unix(),
                ],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    // jobs
    pub fn enqueue_job(
        &self,
        kind: JobKind,
        repository_id: Option<&str>,
        account_id: Option<&str>,
        payload: &str,
        priority: i64,
    ) -> Result<Job> {
        self.with_conn(|conn| {
            let id = new_id();
            let now = now_unix();
            conn.execute(
                "INSERT INTO jobs (id, kind, repository_id, account_id, status, priority,
                    attempts, payload, last_error, next_attempt_at, lease_expires_at,
                    created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'queued', ?5, 0, ?6, NULL, ?7, NULL, ?7, ?7)",
                params![
                    id,
                    kind.as_str(),
                    repository_id,
                    account_id,
                    priority,
                    payload,
                    now,
                ],
            )
            .map_err(db_err)?;
            Ok(Job {
                id,
                kind,
                repository_id: repository_id.map(str::to_string),
                account_id: account_id.map(str::to_string),
                status: JobStatus::Queued,
                priority,
                attempts: 0,
                payload: payload.to_string(),
                last_error: None,
                next_attempt_at: Some(now),
                lease_expires_at: None,
                created_at: now,
                updated_at: now,
            })
        })
    }

    pub fn has_active_job(
        &self,
        kind: JobKind,
        repository_id: Option<&str>,
        account_id: Option<&str>,
    ) -> Result<bool> {
        self.with_conn(|conn| {
            let exists: Option<i64> = conn
                .query_row(
                    "SELECT 1 FROM jobs
                     WHERE kind = ?1 AND repository_id IS ?2 AND account_id IS ?3
                       AND status IN ('queued', 'running') LIMIT 1",
                    params![kind.as_str(), repository_id, account_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            Ok(exists.is_some())
        })
    }

    pub fn claim_next_job(&self, lease_secs: u64) -> Result<Option<Job>> {
        let mut conn = self.conn.lock().unwrap_or_else(|e| e.into_inner());
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db_err)?;
        let now = now_unix();
        let row = tx
            .query_row(
                &format!(
                    "SELECT {JOB_COLUMNS} FROM jobs
                     WHERE (status = 'queued' AND (next_attempt_at IS NULL OR next_attempt_at <= ?1))
                        OR (status = 'running' AND lease_expires_at IS NOT NULL AND lease_expires_at <= ?1)
                     ORDER BY priority DESC, created_at ASC, rowid ASC LIMIT 1"
                ),
                params![now],
                row_to_job,
            )
            .optional()
            .map_err(db_err)?;
        let Some(job) = row else {
            tx.commit().map_err(db_err)?;
            return Ok(None);
        };
        let lease_expires_at = now + lease_secs.min(i64::MAX as u64) as i64;
        let attempts = job.attempts + 1;
        tx.execute(
            "UPDATE jobs SET status = 'running', attempts = ?2,
                lease_expires_at = ?3, updated_at = ?4 WHERE id = ?1",
            params![job.id, attempts, lease_expires_at, now],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        Ok(Some(Job {
            status: JobStatus::Running,
            attempts,
            lease_expires_at: Some(lease_expires_at),
            updated_at: now,
            ..job
        }))
    }

    pub fn complete_job(&self, job_id: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE jobs SET status = 'succeeded', lease_expires_at = NULL,
                    next_attempt_at = NULL, updated_at = ?2 WHERE id = ?1",
                params![job_id, now_unix()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn fail_job(
        &self,
        job_id: &str,
        error: &str,
        retry_limit: u32,
        base_backoff_secs: u64,
    ) -> Result<()> {
        self.with_conn(|conn| {
            let attempts: Option<i64> = conn
                .query_row(
                    "SELECT attempts FROM jobs WHERE id = ?1",
                    params![job_id],
                    |row| row.get(0),
                )
                .optional()
                .map_err(db_err)?;
            let Some(attempts) = attempts else {
                return Ok(());
            };
            let now = now_unix();
            if attempts >= retry_limit as i64 {
                conn.execute(
                    "UPDATE jobs SET status = 'failed', last_error = ?2,
                        lease_expires_at = NULL, next_attempt_at = NULL, updated_at = ?3
                     WHERE id = ?1",
                    params![job_id, error, now],
                )
                .map_err(db_err)?;
            } else {
                let exp = (attempts - 1).clamp(0, 30) as u32;
                let backoff = base_backoff_secs.saturating_mul(1u64 << exp).min(3600);
                conn.execute(
                    "UPDATE jobs SET status = 'queued', last_error = ?2,
                        lease_expires_at = NULL, next_attempt_at = ?3, updated_at = ?4
                     WHERE id = ?1",
                    params![job_id, error, now + backoff as i64, now],
                )
                .map_err(db_err)?;
            }
            Ok(())
        })
    }

    pub fn get_job(&self, job_id: &str) -> Result<Option<Job>> {
        self.with_conn(|conn| {
            conn.query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1"),
                params![job_id],
                row_to_job,
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn list_jobs(&self, limit: usize) -> Result<Vec<Job>> {
        self.with_conn(|conn| {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {JOB_COLUMNS} FROM jobs ORDER BY created_at DESC, rowid DESC LIMIT ?1"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![limit as i64], row_to_job)
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<Vec<_>>>().map_err(db_err)
        })
    }

    pub fn retry_failed_jobs(&self) -> Result<usize> {
        self.with_conn(|conn| {
            let changed = conn
                .execute(
                    "UPDATE jobs SET status = 'queued', attempts = 0, next_attempt_at = ?1,
                        lease_expires_at = NULL, updated_at = ?1
                     WHERE status = 'failed'",
                    params![now_unix()],
                )
                .map_err(db_err)?;
            Ok(changed)
        })
    }

    // runs/events/cursors
    pub fn record_sync_run(&self, repo_id: &str, status: &str, summary: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sync_runs (repository_id, status, summary, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![repo_id, status, summary, now_unix()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn record_event(&self, kind: &str, repo_id: Option<&str>, payload: &str) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO events (kind, repository_id, payload, created_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![kind, repo_id, payload, now_unix()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }

    pub fn get_cursor(&self, account_id: &str) -> Result<Option<(Option<String>, i64)>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT cursor, updated_at FROM provider_cursors WHERE account_id = ?1",
                params![account_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(db_err)
        })
    }

    pub fn set_cursor(&self, account_id: &str, cursor: Option<&str>) -> Result<()> {
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO provider_cursors (account_id, cursor, updated_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT(account_id) DO UPDATE SET
                    cursor = excluded.cursor,
                    updated_at = excluded.updated_at",
                params![account_id, cursor, now_unix()],
            )
            .map_err(db_err)?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str) -> Account {
        Account {
            id: id.to_string(),
            provider: ProviderKind::GitHub,
            namespace: Some(format!("ns-{id}")),
            handle: Some(id.to_string()),
            credential_ref: Some("GITHUB_TOKEN".to_string()),
        }
    }

    fn remote(account_id: &str, external_id: &str) -> RemoteRepository {
        RemoteRepository {
            account_id: account_id.to_string(),
            provider: ProviderKind::GitHub,
            external_id: external_id.to_string(),
            namespace: "ns".to_string(),
            name: "repo".to_string(),
            clone_url: "https://example.com/a/b.git".to_string(),
            push_url: "https://example.com/a/b.git".to_string(),
            description: Some("desc".to_string()),
            private: false,
            default_branch: Some("main".to_string()),
        }
    }

    fn conflict(repo_id: &str, id: &str, left_oid: &str) -> Conflict {
        Conflict {
            id: id.to_string(),
            repository_id: repo_id.to_string(),
            ref_kind: RefKind::Branch,
            ref_name: "main".to_string(),
            left_account_id: "a1".to_string(),
            right_account_id: "a2".to_string(),
            left_oid: Some(left_oid.to_string()),
            right_oid: Some("r2".to_string()),
            last_synced_oid: Some("base".to_string()),
            reason: "diverged".to_string(),
            status: "open".to_string(),
            resolution: None,
            created_at: 100,
            resolved_at: None,
        }
    }

    fn setup(store: &Store) -> Repository {
        store.upsert_account(&account("a1")).unwrap();
        store.upsert_account(&account("a2")).unwrap();
        store
            .create_repository(
                "demo",
                Some("d"),
                Visibility::Private,
                &SyncPolicy::default(),
            )
            .unwrap()
    }

    #[test]
    fn account_crud() {
        let store = Store::open_in_memory().unwrap();
        let mut a = account("a1");
        store.upsert_account(&a).unwrap();
        assert_eq!(store.get_account("a1").unwrap().unwrap().id, "a1");
        assert!(store.get_account("missing").unwrap().is_none());

        a.namespace = Some("changed".to_string());
        store.upsert_account(&a).unwrap();
        let got = store.get_account("a1").unwrap().unwrap();
        assert_eq!(got.namespace.as_deref(), Some("changed"));

        store.upsert_account(&account("a2")).unwrap();
        assert_eq!(store.list_accounts().unwrap().len(), 2);

        store.delete_account("a1").unwrap();
        assert!(store.get_account("a1").unwrap().is_none());
        assert_eq!(store.list_accounts().unwrap().len(), 1);
    }

    #[test]
    fn repository_crud_and_policy() {
        let store = Store::open_in_memory().unwrap();
        let repo = setup(&store);
        assert_eq!(repo.id.len(), 36);
        assert_eq!(repo.status, "pending");
        assert!(repo.description.is_some());

        assert_eq!(
            store.get_repository(&repo.id).unwrap().unwrap().name,
            "demo"
        );
        assert_eq!(store.get_repository("demo").unwrap().unwrap().id, repo.id);
        assert!(store.find_repository_by_name("demo").unwrap().is_some());
        assert!(store.get_repository("nope").unwrap().is_none());

        let dup = store.create_repository("demo", None, Visibility::Public, &SyncPolicy::default());
        assert!(matches!(dup, Err(RitlayError::Conflict(_))));

        let mut policy = SyncPolicy::default();
        policy.mode = SyncMode::PushOnly;
        policy.primary_account = Some("a1".to_string());
        policy.conflict_policy = ConflictPolicy::PreferPrimary;
        policy.sync_tags = false;
        policy.allow_force_push = true;
        store.update_repository_policy(&repo.id, &policy).unwrap();
        let got = store.get_repository(&repo.id).unwrap().unwrap();
        assert_eq!(got.policy.mode, SyncMode::PushOnly);
        assert_eq!(got.policy.primary_account.as_deref(), Some("a1"));
        assert_eq!(got.policy.conflict_policy, ConflictPolicy::PreferPrimary);
        assert!(!got.policy.sync_tags);
        assert!(got.policy.allow_force_push);

        store
            .set_repository_status(&repo.id, "synced", Some("ok"), Some(1234))
            .unwrap();
        let got = store.get_repository(&repo.id).unwrap().unwrap();
        assert_eq!(got.status, "synced");
        assert_eq!(got.status_detail.as_deref(), Some("ok"));
        assert_eq!(got.last_sync_at, Some(1234));
        store
            .set_repository_status(&repo.id, "error", Some("bad"), None)
            .unwrap();
        let got = store.get_repository(&repo.id).unwrap().unwrap();
        assert_eq!(got.status, "error");
        assert_eq!(got.last_sync_at, Some(1234));

        store
            .create_repository("second", None, Visibility::Public, &SyncPolicy::default())
            .unwrap();
        assert_eq!(store.list_repositories().unwrap().len(), 2);

        store.delete_repository(&repo.id).unwrap();
        assert!(store.get_repository(&repo.id).unwrap().is_none());
        assert_eq!(store.list_repositories().unwrap().len(), 1);
    }

    #[test]
    fn remotes_upsert_lookup_delete_reassign() {
        let store = Store::open_in_memory().unwrap();
        let repo = setup(&store);
        let repo2 = store
            .create_repository("other", None, Visibility::Public, &SyncPolicy::default())
            .unwrap();

        let mut r = remote("a1", "ext-1");
        store.upsert_remote(&repo.id, &r).unwrap();
        r.push_url = "ssh://push".to_string();
        r.private = true;
        store.upsert_remote(&repo.id, &r).unwrap();

        let with_remotes = store.get_repository(&repo.id).unwrap().unwrap();
        assert_eq!(with_remotes.remotes.len(), 1);
        assert_eq!(with_remotes.remotes[0].push_url, "ssh://push");
        assert!(with_remotes.remotes[0].private);

        let found = store
            .find_repository_by_remote("a1", "ext-1")
            .unwrap()
            .unwrap();
        assert_eq!(found.id, repo.id);
        assert!(
            store
                .find_repository_by_remote("a2", "ext-1")
                .unwrap()
                .is_none()
        );

        store.reassign_remote(&repo.id, &repo2.id, "a1").unwrap();
        let found = store
            .find_repository_by_remote("a1", "ext-1")
            .unwrap()
            .unwrap();
        assert_eq!(found.id, repo2.id);
        assert!(
            store
                .get_repository(&repo.id)
                .unwrap()
                .unwrap()
                .remotes
                .is_empty()
        );

        store.delete_remote(&repo2.id, "a1").unwrap();
        assert!(
            store
                .find_repository_by_remote("a1", "ext-1")
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn snapshots_upsert_list_delete() {
        let store = Store::open_in_memory().unwrap();
        let repo = setup(&store);
        let mut snap = RefSnapshot {
            repository_id: repo.id.clone(),
            left_account_id: "a1".to_string(),
            right_account_id: "a2".to_string(),
            ref_kind: RefKind::Branch,
            ref_name: "main".to_string(),
            left_oid: Some("l1".to_string()),
            right_oid: Some("r1".to_string()),
            last_synced_oid: Some("s1".to_string()),
            updated_at: 10,
        };
        store.upsert_snapshot(&snap).unwrap();
        let got = store
            .get_snapshot(&repo.id, "a1", "a2", RefKind::Branch, "main")
            .unwrap()
            .unwrap();
        assert_eq!(got, snap);

        snap.left_oid = Some("l2".to_string());
        snap.updated_at = 20;
        store.upsert_snapshot(&snap).unwrap();
        let got = store
            .get_snapshot(&repo.id, "a1", "a2", RefKind::Branch, "main")
            .unwrap()
            .unwrap();
        assert_eq!(got.left_oid.as_deref(), Some("l2"));
        assert_eq!(got.updated_at, 20);

        let tag = RefSnapshot {
            ref_kind: RefKind::Tag,
            ref_name: "v1".to_string(),
            ..snap.clone()
        };
        store.upsert_snapshot(&tag).unwrap();
        assert_eq!(store.list_snapshots(&repo.id, "a1", "a2").unwrap().len(), 2);
        assert!(
            store
                .get_snapshot(&repo.id, "a2", "a1", RefKind::Branch, "main")
                .unwrap()
                .is_none()
        );

        store
            .delete_snapshot(&repo.id, "a1", "a2", RefKind::Branch, "main")
            .unwrap();
        assert!(
            store
                .get_snapshot(&repo.id, "a1", "a2", RefKind::Branch, "main")
                .unwrap()
                .is_none()
        );
        assert_eq!(store.list_snapshots(&repo.id, "a1", "a2").unwrap().len(), 1);
    }

    #[test]
    fn conflicts_dedupe_and_resolve() {
        let store = Store::open_in_memory().unwrap();
        let repo = setup(&store);
        store
            .upsert_conflict(&conflict(&repo.id, "c1", "l1"))
            .unwrap();
        store
            .upsert_conflict(&conflict(&repo.id, "c2", "l2"))
            .unwrap();

        let open = store.list_conflicts(Some(&repo.id), true).unwrap();
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].id, "c1");
        assert_eq!(open[0].left_oid.as_deref(), Some("l2"));
        assert_eq!(store.list_conflicts(None, false).unwrap().len(), 1);

        store.resolve_conflict("c1", "left").unwrap();
        assert!(
            store
                .list_conflicts(Some(&repo.id), true)
                .unwrap()
                .is_empty()
        );
        let all = store.list_conflicts(None, false).unwrap();
        assert_eq!(all[0].status, "resolved");
        assert_eq!(all[0].resolution.as_deref(), Some("left"));
        assert!(all[0].resolved_at.is_some());

        // new conflict after resolved can be inserted and then resolved by ref
        store
            .upsert_conflict(&conflict(&repo.id, "c3", "l3"))
            .unwrap();
        assert_eq!(store.list_conflicts(Some(&repo.id), true).unwrap().len(), 1);
        store
            .resolve_conflicts_for_ref(&repo.id, "a1", "a2", RefKind::Branch, "main", "right")
            .unwrap();
        assert!(
            store
                .list_conflicts(Some(&repo.id), true)
                .unwrap()
                .is_empty()
        );

        let repo2 = store
            .create_repository("two", None, Visibility::Public, &SyncPolicy::default())
            .unwrap();
        store
            .upsert_conflict(&conflict(&repo2.id, "c4", "x"))
            .unwrap();
        assert_eq!(
            store.list_conflicts(Some(&repo.id), false).unwrap().len(),
            2
        );
        assert_eq!(
            store.list_conflicts(Some(&repo2.id), true).unwrap().len(),
            1
        );
    }

    #[test]
    fn jobs_enqueue_claim_complete() {
        let store = Store::open_in_memory().unwrap();
        let repo = setup(&store);
        let low = store
            .enqueue_job(JobKind::Sync, Some(&repo.id), None, "{}", 1)
            .unwrap();
        let high = store
            .enqueue_job(JobKind::Sync, Some(&repo.id), None, "{\"x\":1}", 5)
            .unwrap();
        assert_eq!(low.status, JobStatus::Queued);
        assert!(
            store
                .has_active_job(JobKind::Sync, Some(&repo.id), None)
                .unwrap()
        );
        assert!(
            !store
                .has_active_job(JobKind::Discover, Some(&repo.id), None)
                .unwrap()
        );

        let claimed = store.claim_next_job(60).unwrap().unwrap();
        assert_eq!(claimed.id, high.id);
        assert_eq!(claimed.status, JobStatus::Running);
        assert_eq!(claimed.attempts, 1);
        assert!(claimed.lease_expires_at.is_some());

        // high job is now leased, so the next claim gets the low one
        let second = store.claim_next_job(60).unwrap().unwrap();
        assert_eq!(second.id, low.id);
        assert!(store.claim_next_job(60).unwrap().is_none());

        store.complete_job(&high.id).unwrap();
        let done = store.get_job(&high.id).unwrap().unwrap();
        assert_eq!(done.status, JobStatus::Succeeded);
        assert!(done.lease_expires_at.is_none());
        assert!(
            store
                .has_active_job(JobKind::Sync, Some(&repo.id), None)
                .unwrap()
        );

        store.complete_job(&low.id).unwrap();
        assert!(
            !store
                .has_active_job(JobKind::Sync, Some(&repo.id), None)
                .unwrap()
        );

        assert_eq!(store.list_jobs(10).unwrap().len(), 2);
        assert_eq!(store.list_jobs(1).unwrap().len(), 1);
    }

    #[test]
    fn job_lease_expiry_and_fail_backoff() {
        let store = Store::open_in_memory().unwrap();
        let _repo = setup(&store);
        let job = store
            .enqueue_job(JobKind::Discover, None, Some("a1"), "{}", 0)
            .unwrap();

        let claimed = store.claim_next_job(60).unwrap().unwrap();
        assert_eq!(claimed.attempts, 1);
        // expire the lease directly so the expired-lease branch of claim is exercised
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE jobs SET lease_expires_at = 0 WHERE id = ?1",
                    params![job.id],
                )
                .map_err(db_err)?;
                Ok(())
            })
            .unwrap();
        let reclaimed = store.claim_next_job(60).unwrap().unwrap();
        assert_eq!(reclaimed.id, job.id);
        assert_eq!(reclaimed.attempts, 2);

        // attempts=2, base=10 => backoff 20s, queued (retry_limit 3)
        store.fail_job(&job.id, "boom", 3, 10).unwrap();
        let after = store.get_job(&job.id).unwrap().unwrap();
        assert_eq!(after.status, JobStatus::Queued);
        assert_eq!(after.last_error.as_deref(), Some("boom"));
        assert!(after.lease_expires_at.is_none());
        let now = now_unix();
        let next = after.next_attempt_at.unwrap();
        assert!(
            next >= now + 19 && next <= now + 21,
            "next={next} now={now}"
        );
        // not due immediately
        assert!(store.claim_next_job(60).unwrap().is_none());

        // force due and fail at retry limit -> failed
        store
            .with_conn(|conn| {
                conn.execute(
                    "UPDATE jobs SET next_attempt_at = 0 WHERE id = ?1",
                    params![job.id],
                )
                .map_err(db_err)?;
                Ok(())
            })
            .unwrap();
        let claimed = store.claim_next_job(60).unwrap().unwrap();
        assert_eq!(claimed.attempts, 3);
        store.fail_job(&job.id, "boom2", 3, 10).unwrap();
        let failed = store.get_job(&job.id).unwrap().unwrap();
        assert_eq!(failed.status, JobStatus::Failed);
        assert!(failed.next_attempt_at.is_none());

        assert!(
            !store
                .has_active_job(JobKind::Discover, None, Some("a1"))
                .unwrap()
        );
        assert_eq!(store.retry_failed_jobs().unwrap(), 1);
        let retried = store.get_job(&job.id).unwrap().unwrap();
        assert_eq!(retried.status, JobStatus::Queued);
        assert_eq!(retried.attempts, 0);
        assert!(store.claim_next_job(60).unwrap().is_some());

        // backoff capped at 1h
        let cap_job = store
            .enqueue_job(JobKind::Sync, None, None, "{}", 0)
            .unwrap();
        let claimed = store.claim_next_job(60).unwrap().unwrap();
        assert_eq!(claimed.id, cap_job.id);
        let before = now_unix();
        store.fail_job(&cap_job.id, "err", 100, 100_000).unwrap();
        let capped = store.get_job(&cap_job.id).unwrap().unwrap();
        let next = capped.next_attempt_at.unwrap();
        assert!(next >= before + 3600 && next <= now_unix() + 3600);
    }

    #[test]
    fn runs_events_cursors() {
        let store = Store::open_in_memory().unwrap();
        let repo = setup(&store);
        store
            .record_sync_run(&repo.id, "synced", "all good")
            .unwrap();
        store
            .record_event("sync", Some(&repo.id), "{\"ok\":true}")
            .unwrap();
        store.record_event("daemon", None, "{}").unwrap();

        assert!(store.get_cursor("a1").unwrap().is_none());
        store.set_cursor("a1", Some("c1")).unwrap();
        let (cursor, updated) = store.get_cursor("a1").unwrap().unwrap();
        assert_eq!(cursor.as_deref(), Some("c1"));
        assert!(updated > 0);
        store.set_cursor("a1", None).unwrap();
        let (cursor, _) = store.get_cursor("a1").unwrap().unwrap();
        assert!(cursor.is_none());
    }

    #[test]
    fn temp_file_wal_persistence_and_cascade() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("ritlay.db");
        let repo_id;
        {
            let store = Store::open(&path).unwrap();
            let repo = setup(&store);
            repo_id = repo.id.clone();
            store.upsert_remote(&repo.id, &remote("a1", "ext")).unwrap();
            store
                .upsert_snapshot(&RefSnapshot {
                    repository_id: repo.id.clone(),
                    left_account_id: "a1".to_string(),
                    right_account_id: "a2".to_string(),
                    ref_kind: RefKind::Branch,
                    ref_name: "main".to_string(),
                    left_oid: None,
                    right_oid: None,
                    last_synced_oid: None,
                    updated_at: 1,
                })
                .unwrap();
            store
                .upsert_conflict(&conflict(&repo.id, "c1", "l"))
                .unwrap();
            store.record_sync_run(&repo.id, "synced", "x").unwrap();
            store.record_event("ev", Some(&repo.id), "{}").unwrap();
            store
                .enqueue_job(JobKind::Sync, Some(&repo.id), Some("a1"), "{}", 0)
                .unwrap();
            let mode: String = store
                .with_conn(|conn| {
                    conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))
                        .map_err(db_err)
                })
                .unwrap();
            assert_eq!(mode.to_lowercase(), "wal");
            let fk: i64 = store
                .with_conn(|conn| {
                    conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))
                        .map_err(db_err)
                })
                .unwrap();
            assert_eq!(fk, 1);
        }
        {
            let store = Store::open(&path).unwrap();
            let repo = store.get_repository(&repo_id).unwrap().unwrap();
            assert_eq!(repo.name, "demo");
            assert_eq!(repo.remotes.len(), 1);
            // delete account cascades remotes and jobs tied to it
            store.delete_account("a1").unwrap();
            let repo = store.get_repository(&repo_id).unwrap().unwrap();
            assert!(repo.remotes.is_empty());
            assert_eq!(store.list_jobs(10).unwrap().len(), 0);
            // delete repository cascades snapshots/conflicts
            store.delete_repository(&repo_id).unwrap();
            assert!(
                store
                    .list_snapshots(&repo_id, "a1", "a2")
                    .unwrap()
                    .is_empty()
            );
            assert!(
                store
                    .list_conflicts(Some(&repo_id), false)
                    .unwrap()
                    .is_empty()
            );
        }
    }
}
