use anyhow::{Context, Result, anyhow, bail};
use clap::{ArgAction, Parser, Subcommand};
use relay_core::ports::redact_url;
use relay_core::{Account, Config, ConflictPolicy, Paths, ProviderKind, SyncMode};
use relay_daemon::Service;
use relay_daemon::ipc;
use relay_providers::provider_for_account;
use relay_store::Store;
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::str::FromStr;
use std::time::Duration;

mod local;

#[derive(Parser)]
#[command(
    name = "ritlay",
    version,
    about = "Local-first multi-provider Git sync"
)]
struct Cli {
    /// Path to config.toml (defaults to the XDG config path)
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Init {
        #[arg(long)]
        json: bool,
    },
    Account {
        #[command(subcommand)]
        command: AccountCmd,
    },
    Discover {
        #[arg(long)]
        provider: Option<String>,
        #[arg(long)]
        account: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Repo {
        #[command(subcommand)]
        command: RepoCmd,
    },
    Sync {
        name: Option<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    Policy {
        #[command(subcommand)]
        command: PolicyCmd,
    },
    Conflict {
        #[command(subcommand)]
        command: ConflictCmd,
    },
    Job {
        #[command(subcommand)]
        command: JobCmd,
    },
    Daemon {
        #[command(subcommand)]
        command: DaemonCmd,
    },
    Doctor {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum AccountCmd {
    Ls {
        #[arg(long)]
        json: bool,
    },
    Add {
        provider: String,
        #[arg(long)]
        id: Option<String>,
        #[arg(long)]
        namespace: Option<String>,
        #[arg(long)]
        handle: Option<String>,
        #[arg(long)]
        credential_ref: Option<String>,
    },
    Test {
        id: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Remove {
        id: String,
    },
}

#[derive(Subcommand)]
enum RepoCmd {
    Ls {
        #[arg(long)]
        unmapped: bool,
        #[arg(long)]
        json: bool,
    },
    Get {
        name: String,
        #[arg(long)]
        json: bool,
    },
    Link {
        name: String,
        #[arg(long)]
        account: String,
        #[arg(long)]
        remote: String,
    },
    Unlink {
        name: String,
        #[arg(long)]
        provider: String,
    },
    /// Register an existing local git checkout by reading its remotes (no provider token needed).
    Register {
        #[arg(default_value = ".")]
        path: PathBuf,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum PolicyCmd {
    Set {
        name: String,
        #[arg(long)]
        mode: Option<String>,
        #[arg(long)]
        primary: Option<String>,
        #[arg(long)]
        conflict_policy: Option<String>,
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = clap::value_parser!(bool))]
        auto_create: Option<bool>,
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = clap::value_parser!(bool))]
        sync_branches: Option<bool>,
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = clap::value_parser!(bool))]
        sync_tags: Option<bool>,
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = clap::value_parser!(bool))]
        auto_delete: Option<bool>,
        #[arg(long, value_name = "BOOL", action = ArgAction::Set, value_parser = clap::value_parser!(bool))]
        allow_force_push: Option<bool>,
    },
}

#[derive(Subcommand)]
enum ConflictCmd {
    Ls {
        #[arg(long)]
        json: bool,
    },
    Inspect {
        name: String,
        #[arg(long)]
        json: bool,
    },
    Resolve {
        name: String,
        #[arg(long)]
        strategy: String,
    },
}

#[derive(Subcommand)]
enum JobCmd {
    Ls {
        #[arg(long)]
        json: bool,
    },
    Retry {
        #[arg(long)]
        failed: bool,
    },
}

#[derive(Subcommand)]
enum DaemonCmd {
    Run,
    Start,
    Stop,
    Status {
        #[arg(long)]
        json: bool,
    },
    Pause,
    Resume,
}

struct Ctx {
    paths: Paths,
    config_path: PathBuf,
    config_arg: Option<PathBuf>,
}

impl Ctx {
    fn from_cli(config: Option<PathBuf>) -> Self {
        let paths = Paths::from_env();
        let config_path = config.clone().unwrap_or_else(|| paths.config_path());
        Self {
            paths,
            config_path,
            config_arg: config,
        }
    }

    fn require_config(&self) -> Result<Config> {
        if !self.config_path.exists() {
            bail!(
                "config not found at {}; run `ritlay init` first",
                self.config_path.display()
            );
        }
        Config::load(&self.config_path).map_err(|e| anyhow!(e))
    }

    fn store(&self) -> Result<Store> {
        self.paths.ensure_dirs()?;
        Store::open(&self.paths.db_path()).map_err(|e| anyhow!(e))
    }
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    if let Err(err) = run(cli).await {
        eprintln!("error: {err:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    let ctx = Ctx::from_cli(cli.config);
    match cli.command {
        Commands::Init { json } => cmd_init(&ctx, json),
        Commands::Account { command } => cmd_account(&ctx, command).await,
        Commands::Discover {
            provider,
            account,
            json,
        } => cmd_discover(&ctx, provider, account, json).await,
        Commands::Repo { command } => cmd_repo(&ctx, command),
        Commands::Sync {
            name,
            all,
            dry_run,
            json,
        } => cmd_sync(&ctx, name, all, dry_run, json).await,
        Commands::Policy { command } => cmd_policy(&ctx, command),
        Commands::Conflict { command } => cmd_conflict(&ctx, command).await,
        Commands::Job { command } => cmd_job(&ctx, command),
        Commands::Daemon { command } => cmd_daemon(&ctx, command).await,
        Commands::Doctor { json } => cmd_doctor(&ctx, json),
    }
}

fn emit_json<T: Serialize>(value: &T) -> Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

fn opt_dash(value: Option<&str>) -> &str {
    value.filter(|v| !v.is_empty()).unwrap_or("-")
}

fn fmt_ts(ts: Option<i64>) -> String {
    ts.map(|t| t.to_string()).unwrap_or_else(|| "-".into())
}

fn merged_accounts(store: &Store, config: &Config) -> Result<Vec<Account>> {
    let mut map: BTreeMap<String, Account> = BTreeMap::new();
    for account in store.list_accounts()? {
        map.insert(account.id.clone(), account);
    }
    // Config is user-editable and carries credential_ref edits, so it wins on conflicts.
    for account in &config.accounts {
        map.insert(account.id.clone(), account.clone());
    }
    Ok(map.into_values().collect())
}

fn cmd_init(ctx: &Ctx, json: bool) -> Result<()> {
    ctx.paths.ensure_dirs()?;
    let mut created = false;
    if !ctx.config_path.exists() {
        Config::default()
            .save(&ctx.config_path)
            .map_err(|e| anyhow!(e))?;
        created = true;
    }
    // Opening the store creates the schema; dirs were ensured above.
    let store_path = ctx.paths.db_path();
    Store::open(&store_path).map_err(|e| anyhow!(e))?;

    let info = json!({
        "config": ctx.config_path.display().to_string(),
        "config_created": created,
        "data_dir": ctx.paths.data_dir.display().to_string(),
        "state_dir": ctx.paths.state_dir.display().to_string(),
        "runtime_dir": ctx.paths.runtime_dir.display().to_string(),
        "db": store_path.display().to_string(),
        "cache": ctx.paths.cache_dir().display().to_string(),
        "socket": ctx.paths.socket_path().display().to_string(),
    });
    if json {
        emit_json(&info)?;
    } else {
        println!(
            "config: {} ({})",
            ctx.config_path.display(),
            if created { "created" } else { "existing" }
        );
        println!("db: {}", store_path.display());
        println!("cache: {}", ctx.paths.cache_dir().display());
        println!("state: {}", ctx.paths.state_dir.display());
        println!("runtime: {}", ctx.paths.runtime_dir.display());
    }
    Ok(())
}

async fn cmd_account(ctx: &Ctx, command: AccountCmd) -> Result<()> {
    match command {
        AccountCmd::Ls { json } => {
            let config = ctx.require_config()?;
            let store = ctx.store()?;
            let accounts = merged_accounts(&store, &config)?;
            if json {
                emit_json(&accounts)?;
            } else {
                println!(
                    "{:<20} {:<10} {:<20} {:<20} {}",
                    "ID", "PROVIDER", "NAMESPACE", "HANDLE", "CREDENTIAL"
                );
                for account in &accounts {
                    println!(
                        "{:<20} {:<10} {:<20} {:<20} {}",
                        account.id,
                        account.provider,
                        opt_dash(account.namespace.as_deref()),
                        opt_dash(account.handle.as_deref()),
                        opt_dash(account.credential_ref.as_deref())
                    );
                }
            }
            Ok(())
        }
        AccountCmd::Add {
            provider,
            id,
            namespace,
            handle,
            credential_ref,
        } => {
            let kind = ProviderKind::from_str(&provider).map_err(|e| anyhow!(e))?;
            let mut config = ctx.require_config()?;
            let account = Account {
                id: id.unwrap_or_else(|| kind.as_str().to_string()),
                provider: kind,
                namespace,
                handle,
                credential_ref,
            };
            config.accounts.retain(|a| a.id != account.id);
            config.accounts.push(account.clone());
            config.save(&ctx.config_path).map_err(|e| anyhow!(e))?;
            let store = ctx.store()?;
            store.upsert_account(&account)?;
            println!("account {} saved ({})", account.id, account.provider);
            Ok(())
        }
        AccountCmd::Test { id, json } => cmd_account_test(ctx, id, json).await,
        AccountCmd::Remove { id } => {
            let mut config = ctx.require_config()?;
            let existed = config.accounts.iter().any(|a| a.id == id);
            config.accounts.retain(|a| a.id != id);
            config.save(&ctx.config_path).map_err(|e| anyhow!(e))?;
            let store = ctx.store()?;
            let in_store = store.get_account(&id)?.is_some();
            store.delete_account(&id)?;
            if !existed && !in_store {
                bail!("account not found: {id}");
            }
            println!("account {id} removed");
            Ok(())
        }
    }
}

async fn cmd_account_test(ctx: &Ctx, id: Option<String>, json: bool) -> Result<()> {
    let config = ctx.require_config()?;
    let store = ctx.store()?;
    let accounts = merged_accounts(&store, &config)?;
    let selected: Vec<Account> = match &id {
        Some(id) => {
            let account = accounts
                .into_iter()
                .find(|a| &a.id == id)
                .ok_or_else(|| anyhow!("account not found: {id}"))?;
            vec![account]
        }
        None => accounts,
    };
    let timeout = Duration::from_secs(config.network.connect_timeout_secs.max(1));
    let mut results = Vec::new();
    let mut failed = false;

    for account in selected {
        let result = if account.is_local_only() {
            json!({
                "account": account.id,
                "provider": account.provider.to_string(),
                "ok": true,
                "identity": account,
                "detail": "local registration account (no provider API/token needed)",
            })
        } else {
            match provider_for_account(&account, timeout) {
                Ok(provider) => match provider.authenticate().await {
                    Ok(identity) => json!({
                        "account": account.id,
                        "provider": account.provider.to_string(),
                        "ok": true,
                        "identity": identity,
                    }),
                    Err(err) => json!({
                        "account": account.id,
                        "provider": account.provider.to_string(),
                        "ok": false,
                        "error": err.to_string(),
                    }),
                },
                Err(err) => json!({
                    "account": account.id,
                    "provider": account.provider.to_string(),
                    "ok": false,
                    "error": err.to_string(),
                }),
            }
        };
        if result.get("ok").and_then(Value::as_bool) != Some(true) {
            failed = true;
        }
        results.push(result);
    }

    if json {
        if id.is_some() {
            let single = results
                .first()
                .cloned()
                .unwrap_or_else(|| json!({"ok": false, "error": "account not found"}));
            emit_json(&single)?;
        } else {
            emit_json(&Value::Array(results.clone()))?;
        }
    } else {
        for result in &results {
            let account = result["account"].as_str().unwrap_or("?");
            let provider = result["provider"].as_str().unwrap_or("?");
            if result["ok"].as_bool() == Some(true) {
                let owner = result["identity"]["namespace"]
                    .as_str()
                    .or(result["identity"]["handle"].as_str())
                    .unwrap_or("-");
                println!("ok {account} ({provider}) {owner}");
            } else {
                println!(
                    "FAIL {account} ({provider}): {}",
                    result["error"].as_str().unwrap_or("unknown error")
                );
            }
        }
        if results.is_empty() {
            println!("no accounts configured");
        }
    }

    if failed {
        bail!("account test failed");
    }
    Ok(())
}

async fn cmd_discover(
    ctx: &Ctx,
    provider: Option<String>,
    account: Option<String>,
    json: bool,
) -> Result<()> {
    let config = ctx.require_config()?;
    let provider_kind = match provider.as_deref() {
        Some(p) => Some(ProviderKind::from_str(p).map_err(|e| anyhow!(e))?),
        None => None,
    };
    let store = ctx.store()?;
    let accounts = merged_accounts(&store, &config)?;
    if let Some(id) = &account {
        let found = accounts
            .iter()
            .find(|a| &a.id == id)
            .ok_or_else(|| anyhow!("account not found: {id}"))?;
        if let Some(kind) = provider_kind {
            if found.provider != kind {
                bail!("account {id} is provider {}, not {kind}", found.provider);
            }
        }
    }

    ctx.paths.ensure_dirs()?;
    let service = Service::new(config, ctx.paths.clone())?;
    let reports = if let Some(id) = &account {
        vec![service.discover_account(id).await?]
    } else if let Some(kind) = provider_kind {
        let mut reports = Vec::new();
        for acc in accounts.iter().filter(|a| a.provider == kind) {
            reports.push(service.discover_account(&acc.id).await?);
        }
        reports
    } else {
        service.discover_all().await?
    };

    if json {
        emit_json(&serde_json::to_value(&reports)?)?;
    } else {
        for report in &reports {
            println!(
                "{}: discovered={} created={} linked={}{}",
                report.account,
                report.discovered,
                report.created,
                report.linked,
                if report.detail.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", report.detail)
                }
            );
        }
        if reports.is_empty() {
            println!("no accounts discovered");
        }
    }
    Ok(())
}

fn cmd_repo(ctx: &Ctx, command: RepoCmd) -> Result<()> {
    match command {
        RepoCmd::Ls { unmapped, json } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let mut repos = store.list_repositories()?;
            if unmapped {
                repos.retain(|r| r.remotes.len() < 2);
            }
            if json {
                emit_json(&repos)?;
            } else {
                println!(
                    "{:<28} {:<8} {:<12} {}",
                    "NAME", "REMOTES", "STATUS", "LAST SYNC"
                );
                for repo in &repos {
                    println!(
                        "{:<28} {:<8} {:<12} {}",
                        repo.name,
                        repo.remotes.len(),
                        if repo.status.is_empty() {
                            "-"
                        } else {
                            repo.status.as_str()
                        },
                        fmt_ts(repo.last_sync_at)
                    );
                }
            }
            Ok(())
        }
        RepoCmd::Get { name, json } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let repo = store
                .get_repository(&name)?
                .ok_or_else(|| anyhow!("repository not found: {name}"))?;
            let conflicts = store.list_conflicts(Some(&repo.id), true)?;
            if json {
                let mut value = serde_json::to_value(&repo)?;
                if let Value::Object(ref mut map) = value {
                    map.insert("conflicts".into(), serde_json::to_value(&conflicts)?);
                }
                emit_json(&value)?;
            } else {
                println!("name: {}", repo.name);
                println!("id: {}", repo.id);
                println!("visibility: {}", repo.visibility.as_str());
                println!(
                    "status: {}{}",
                    if repo.status.is_empty() {
                        "-"
                    } else {
                        repo.status.as_str()
                    },
                    repo.status_detail
                        .as_deref()
                        .map(|d| format!(" ({d})"))
                        .unwrap_or_default()
                );
                println!("last sync: {}", fmt_ts(repo.last_sync_at));
                if let Some(desc) = &repo.description {
                    println!("description: {desc}");
                }
                println!("remotes:");
                for remote in &repo.remotes {
                    println!(
                        "  {} [{}] {}/{} -> {} (push {}){}",
                        remote.account_id,
                        remote.provider,
                        remote.namespace,
                        remote.name,
                        redact_url(&remote.clone_url),
                        redact_url(&remote.push_url),
                        if remote.private { " private" } else { "" }
                    );
                }
                if repo.remotes.is_empty() {
                    println!("  (none)");
                }
                println!(
                    "policy: mode={} primary={} conflict_policy={} branches={} tags={} auto_create={} auto_delete={} force_push={}",
                    repo.policy.mode.as_str(),
                    repo.policy.primary_account.as_deref().unwrap_or("-"),
                    repo.policy.conflict_policy.as_str(),
                    repo.policy.sync_branches,
                    repo.policy.sync_tags,
                    repo.policy.auto_create,
                    repo.policy.auto_delete,
                    repo.policy.allow_force_push
                );
                println!("open conflicts: {}", conflicts.len());
                for conflict in &conflicts {
                    println!(
                        "  {} {} {} {} [{}]",
                        conflict.id,
                        conflict.ref_kind.as_str(),
                        conflict.ref_name,
                        conflict.reason,
                        conflict.status
                    );
                }
            }
            Ok(())
        }
        RepoCmd::Link {
            name,
            account,
            remote,
        } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let target = store
                .find_repository_by_name(&name)?
                .ok_or_else(|| anyhow!("repository not found: {name}"))?;
            let repos = store.list_repositories()?;
            let matches_remote = |r: &relay_core::RemoteRepository| {
                r.account_id == account && (r.name == remote || r.external_id == remote)
            };
            let source = repos
                .iter()
                .find(|r| r.id != target.id && r.remotes.iter().any(|m| matches_remote(m)))
                .cloned();
            let Some(source) = source else {
                if target.remotes.iter().any(|m| matches_remote(m)) {
                    bail!("remote {remote} is already linked to {}", target.name);
                }
                bail!("no repository linked to account {account} with remote {remote}");
            };
            store.reassign_remote(&source.id, &target.id, &account)?;
            let prefix = format!("{account}:");
            let mut deleted = false;
            if let Some(updated) = store.get_repository(&source.id)? {
                if updated.remotes.is_empty() && updated.name.starts_with(&prefix) {
                    store.delete_repository(&updated.id)?;
                    deleted = true;
                }
            }
            println!(
                "linked remote {remote} (account {account}) to {}",
                target.name
            );
            if deleted {
                println!("deleted auto-created repository {}", source.name);
            }
            Ok(())
        }
        RepoCmd::Unlink { name, provider } => {
            let _config = ctx.require_config()?;
            let kind = ProviderKind::from_str(&provider).map_err(|e| anyhow!(e))?;
            let store = ctx.store()?;
            let repo = store
                .get_repository(&name)?
                .ok_or_else(|| anyhow!("repository not found: {name}"))?;
            let account_ids: BTreeSet<String> = repo
                .remotes
                .iter()
                .filter(|r| r.provider == kind)
                .map(|r| r.account_id.clone())
                .collect();
            if account_ids.is_empty() {
                bail!("no {kind} remote linked to {}", repo.name);
            }
            for account_id in &account_ids {
                store.delete_remote(&repo.id, account_id)?;
            }
            println!(
                "unlinked {} {kind} remote(s) from {}",
                account_ids.len(),
                repo.name
            );
            Ok(())
        }
        RepoCmd::Register { path, name, json } => {
            let config = ctx.require_config()?;
            let store = ctx.store()?;
            let accounts = merged_accounts(&store, &config)?;
            let report =
                local::register_local_repo(&store, &config, &accounts, &path, name.as_deref())?;
            if json {
                emit_json(&report)?;
            } else {
                println!(
                    "registered {} ({}) from {}",
                    report.name,
                    if report.created { "new" } else { "existing" },
                    report.path
                );
                for remote in &report.remotes {
                    println!(
                        "  {} [{}] {}/{} fetch={} push={}",
                        remote.account_id,
                        remote.provider,
                        remote.namespace,
                        remote.name,
                        redact_url(&remote.clone_url),
                        redact_url(&remote.push_url)
                    );
                }
                println!(
                    "next: `ritlay sync {} --dry-run` then `ritlay sync {}`",
                    report.name, report.name
                );
            }
            Ok(())
        }
    }
}

async fn cmd_sync(
    ctx: &Ctx,
    name: Option<String>,
    all: bool,
    dry_run: bool,
    json: bool,
) -> Result<()> {
    let config = ctx.require_config()?;
    if all && name.is_some() {
        bail!("use either a repository NAME or --all, not both");
    }
    let targets: Vec<String> = if let Some(name) = name {
        vec![name]
    } else if all {
        let store = ctx.store()?;
        store
            .list_repositories()?
            .into_iter()
            .map(|repo| repo.id)
            .collect()
    } else {
        bail!("specify a repository NAME or --all");
    };

    ctx.paths.ensure_dirs()?;
    let service = Service::new(config, ctx.paths.clone())?;
    let mut reports = Vec::new();
    for target in targets {
        reports.push(service.sync_blocking(&target, dry_run).await?);
    }

    if json {
        emit_json(&serde_json::to_value(&reports)?)?;
    } else {
        for report in &reports {
            println!(
                "{}: {}{} pushed={} conflicts={} planned={}{}",
                report.repository,
                report.status,
                if report.dry_run { " (dry-run)" } else { "" },
                report.pushed.len(),
                report.conflicts.len(),
                report.planned.len(),
                if report.detail.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", report.detail)
                }
            );
        }
        if reports.is_empty() {
            println!("no repositories to sync");
        }
    }
    Ok(())
}

fn cmd_policy(ctx: &Ctx, command: PolicyCmd) -> Result<()> {
    match command {
        PolicyCmd::Set {
            name,
            mode,
            primary,
            conflict_policy,
            auto_create,
            sync_branches,
            sync_tags,
            auto_delete,
            allow_force_push,
        } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let mut repo = store
                .get_repository(&name)?
                .ok_or_else(|| anyhow!("repository not found: {name}"))?;
            if let Some(mode) = mode {
                repo.policy.mode = SyncMode::from_str(&mode).map_err(|e| anyhow!(e))?;
            }
            if let Some(primary) = primary {
                repo.policy.primary_account = if primary.is_empty() {
                    None
                } else {
                    Some(primary)
                };
            }
            if let Some(policy) = conflict_policy {
                repo.policy.conflict_policy =
                    ConflictPolicy::from_str(&policy).map_err(|e| anyhow!(e))?;
            }
            if let Some(v) = auto_create {
                repo.policy.auto_create = v;
            }
            if let Some(v) = sync_branches {
                repo.policy.sync_branches = v;
            }
            if let Some(v) = sync_tags {
                repo.policy.sync_tags = v;
            }
            if let Some(v) = auto_delete {
                repo.policy.auto_delete = v;
            }
            if let Some(v) = allow_force_push {
                repo.policy.allow_force_push = v;
            }
            store.update_repository_policy(&repo.id, &repo.policy)?;
            println!(
                "{}: mode={} primary={} conflict_policy={} branches={} tags={} auto_create={} auto_delete={} force_push={}",
                repo.name,
                repo.policy.mode.as_str(),
                repo.policy.primary_account.as_deref().unwrap_or("-"),
                repo.policy.conflict_policy.as_str(),
                repo.policy.sync_branches,
                repo.policy.sync_tags,
                repo.policy.auto_create,
                repo.policy.auto_delete,
                repo.policy.allow_force_push
            );
            Ok(())
        }
    }
}

async fn cmd_conflict(ctx: &Ctx, command: ConflictCmd) -> Result<()> {
    match command {
        ConflictCmd::Ls { json } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let conflicts = store.list_conflicts(None, true)?;
            if json {
                emit_json(&conflicts)?;
            } else {
                println!(
                    "{:<36} {:<28} {:<10} {:<16} {}",
                    "ID", "REPOSITORY", "KIND", "REF", "REASON"
                );
                for conflict in &conflicts {
                    println!(
                        "{:<36} {:<28} {:<10} {:<16} {}",
                        conflict.id,
                        conflict.repository_id,
                        conflict.ref_kind.as_str(),
                        conflict.ref_name,
                        conflict.reason
                    );
                }
            }
            Ok(())
        }
        ConflictCmd::Inspect { name, json } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let repo = store
                .get_repository(&name)?
                .ok_or_else(|| anyhow!("repository not found: {name}"))?;
            let conflicts = store.list_conflicts(Some(&repo.id), true)?;
            if json {
                emit_json(&conflicts)?;
            } else {
                if conflicts.is_empty() {
                    println!("no open conflicts for {}", repo.name);
                }
                for conflict in &conflicts {
                    println!(
                        "{} {} {} [{}] {}\n  left={} right={} last_synced={} accounts={}/{}",
                        conflict.id,
                        conflict.ref_kind.as_str(),
                        conflict.ref_name,
                        conflict.status,
                        conflict.reason,
                        conflict.left_oid.as_deref().unwrap_or("-"),
                        conflict.right_oid.as_deref().unwrap_or("-"),
                        conflict.last_synced_oid.as_deref().unwrap_or("-"),
                        conflict.left_account_id,
                        conflict.right_account_id
                    );
                }
            }
            Ok(())
        }
        ConflictCmd::Resolve { name, strategy } => {
            if strategy != "left" && strategy != "right" {
                bail!("strategy must be `left` or `right`");
            }
            let config = ctx.require_config()?;
            ctx.paths.ensure_dirs()?;
            let service = Service::new(config, ctx.paths.clone())?;
            let report = service.resolve_conflicts(&name, &strategy).await?;
            println!(
                "{}: {} pushed={} conflicts={} — {}",
                report.repository,
                report.status,
                report.pushed.len(),
                report.conflicts.len(),
                report.detail
            );
            Ok(())
        }
    }
}

fn cmd_job(ctx: &Ctx, command: JobCmd) -> Result<()> {
    match command {
        JobCmd::Ls { json } => {
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let jobs = store.list_jobs(100)?;
            if json {
                emit_json(&jobs)?;
            } else {
                println!(
                    "{:<36} {:<8} {:<10} {:<8} {:<12} {}",
                    "ID", "KIND", "STATUS", "ATTEMPTS", "NEXT", "ERROR"
                );
                for job in &jobs {
                    println!(
                        "{:<36} {:<8} {:<10} {:<8} {:<12} {}",
                        job.id,
                        job.kind.as_str(),
                        job.status.as_str(),
                        job.attempts,
                        job.next_attempt_at
                            .map(|t| t.to_string())
                            .unwrap_or_else(|| "-".into()),
                        job.last_error.as_deref().unwrap_or("")
                    );
                }
            }
            Ok(())
        }
        JobCmd::Retry { failed } => {
            if !failed {
                bail!("use `ritlay job retry --failed`");
            }
            let _config = ctx.require_config()?;
            let store = ctx.store()?;
            let count = store.retry_failed_jobs()?;
            println!("requeued {count} failed job(s)");
            Ok(())
        }
    }
}

async fn ipc_status(socket: &Path) -> Option<Value> {
    ipc::call(socket, "daemon.status", json!({})).await.ok()
}

async fn cmd_daemon(ctx: &Ctx, command: DaemonCmd) -> Result<()> {
    match command {
        DaemonCmd::Run => {
            let config = ctx.require_config()?;
            ctx.paths.ensure_dirs()?;
            let filter = tracing_subscriber::EnvFilter::try_new(&config.app.log_level)
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
            let _ = tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .try_init();
            relay_daemon::daemon::run(config, ctx.paths.clone()).await?;
            Ok(())
        }
        DaemonCmd::Start => {
            let _config = ctx.require_config()?;
            let socket = ctx.paths.socket_path();
            if let Some(status) = ipc_status(&socket).await {
                let pid = status.get("pid").and_then(Value::as_i64);
                match pid {
                    Some(pid) => println!("daemon already running (pid {pid})"),
                    None => println!("daemon already running"),
                }
                return Ok(());
            }
            ctx.paths.ensure_dirs()?;
            let exe = std::env::current_exe().context("resolve current executable")?;
            let log_path = ctx.paths.logs_dir().join("daemon.log");
            let log_out = OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log_path)
                .with_context(|| format!("open {}", log_path.display()))?;
            let log_err = log_out.try_clone()?;
            let mut cmd = std::process::Command::new(&exe);
            if let Some(cfg) = &ctx.config_arg {
                let cfg = std::fs::canonicalize(cfg).unwrap_or_else(|_| cfg.clone());
                cmd.arg("--config").arg(cfg);
            }
            cmd.arg("daemon").arg("run");
            cmd.stdin(Stdio::null())
                .stdout(Stdio::from(log_out))
                .stderr(Stdio::from(log_err));
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
            let mut child = cmd
                .spawn()
                .with_context(|| format!("spawn {}", exe.display()))?;
            let mut status = None;
            for _ in 0..30 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if let Some(value) = ipc_status(&socket).await {
                    status = Some(value);
                    break;
                }
                if let Some(exit) = child.try_wait()? {
                    bail!("daemon exited early ({exit}); see {}", log_path.display());
                }
            }
            match status {
                Some(value) => {
                    let pid = value
                        .get("pid")
                        .and_then(Value::as_i64)
                        .unwrap_or_else(|| child.id() as i64);
                    println!("started daemon (pid {pid})");
                    Ok(())
                }
                None => bail!(
                    "daemon did not become ready within 3s; see {}",
                    log_path.display()
                ),
            }
        }
        DaemonCmd::Stop => {
            let _config = ctx.require_config()?;
            let socket = ctx.paths.socket_path();
            if !socket.exists() {
                println!("daemon not running");
                return Ok(());
            }
            ipc::call(&socket, "daemon.shutdown", json!({})).await?;
            println!("daemon stopped");
            Ok(())
        }
        DaemonCmd::Status { json } => {
            let _config = ctx.require_config()?;
            let status = ipc_status(&ctx.paths.socket_path()).await;
            if json {
                match &status {
                    Some(value) => emit_json(value)?,
                    None => emit_json(&json!({"running": false}))?,
                }
            } else {
                match status {
                    Some(value) => {
                        let running = value
                            .get("running")
                            .and_then(Value::as_bool)
                            .unwrap_or(true);
                        if !running {
                            println!("stopped");
                        } else {
                            let pid = value.get("pid").and_then(Value::as_i64).unwrap_or(0);
                            let paused = value
                                .get("paused")
                                .and_then(Value::as_bool)
                                .unwrap_or(false);
                            println!("running (pid {pid}, paused={paused})");
                            if let Some(cache) = value.get("cache_dir").and_then(Value::as_str) {
                                println!("cache: {cache}");
                            }
                            if let Some(db) = value.get("db_path").and_then(Value::as_str) {
                                println!("db: {db}");
                            }
                        }
                    }
                    None => println!("stopped"),
                }
            }
            Ok(())
        }
        DaemonCmd::Pause => {
            let _config = ctx.require_config()?;
            let socket = ctx.paths.socket_path();
            ipc::call(&socket, "daemon.pause", json!({})).await?;
            println!("daemon paused");
            Ok(())
        }
        DaemonCmd::Resume => {
            let _config = ctx.require_config()?;
            let socket = ctx.paths.socket_path();
            ipc::call(&socket, "daemon.resume", json!({})).await?;
            println!("daemon resumed");
            Ok(())
        }
    }
}

#[derive(Serialize)]
struct DoctorCheck {
    name: String,
    ok: bool,
    critical: bool,
    detail: String,
}

#[derive(Serialize)]
struct DoctorReport {
    ok: bool,
    checks: Vec<DoctorCheck>,
}

fn cmd_doctor(ctx: &Ctx, json: bool) -> Result<()> {
    let mut checks: Vec<DoctorCheck> = Vec::new();

    // git
    let git_check = match std::process::Command::new("git").arg("--version").output() {
        Ok(output) if output.status.success() => {
            let detail = String::from_utf8_lossy(&output.stdout).trim().to_string();
            DoctorCheck {
                name: "git".into(),
                ok: true,
                critical: true,
                detail: if detail.is_empty() {
                    "git available".into()
                } else {
                    detail
                },
            }
        }
        Ok(output) => DoctorCheck {
            name: "git".into(),
            ok: false,
            critical: true,
            detail: format!("git --version exited with {}", output.status),
        },
        Err(err) => DoctorCheck {
            name: "git".into(),
            ok: false,
            critical: true,
            detail: format!("cannot run git --version: {err}"),
        },
    };
    checks.push(git_check);

    // config
    let config_opt = if ctx.config_path.exists() {
        match Config::load(&ctx.config_path) {
            Ok(config) => {
                checks.push(DoctorCheck {
                    name: "config".into(),
                    ok: true,
                    critical: true,
                    detail: format!("loaded {}", ctx.config_path.display()),
                });
                Some(config)
            }
            Err(err) => {
                checks.push(DoctorCheck {
                    name: "config".into(),
                    ok: false,
                    critical: true,
                    detail: err,
                });
                None
            }
        }
    } else {
        checks.push(DoctorCheck {
            name: "config".into(),
            ok: false,
            critical: true,
            detail: format!(
                "missing at {} (run `ritlay init`)",
                ctx.config_path.display()
            ),
        });
        None
    };

    let dirs = ctx.paths.ensure_dirs();
    let store_opt = match &dirs {
        Ok(()) => match Store::open(&ctx.paths.db_path()) {
            Ok(store) => {
                checks.push(DoctorCheck {
                    name: "database".into(),
                    ok: true,
                    critical: true,
                    detail: format!("opened {}", ctx.paths.db_path().display()),
                });
                Some(store)
            }
            Err(err) => {
                checks.push(DoctorCheck {
                    name: "database".into(),
                    ok: false,
                    critical: true,
                    detail: err.to_string(),
                });
                None
            }
        },
        Err(err) => {
            checks.push(DoctorCheck {
                name: "database".into(),
                ok: false,
                critical: true,
                detail: format!("cannot create data directories: {err}"),
            });
            None
        }
    };

    let cache_check = match &dirs {
        Ok(()) => {
            let cache_dir = ctx.paths.cache_dir();
            let probe = cache_dir.join(format!(".doctor-{}", std::process::id()));
            match std::fs::write(&probe, b"ok").and_then(|_| std::fs::remove_file(&probe)) {
                Ok(()) => DoctorCheck {
                    name: "cache".into(),
                    ok: true,
                    critical: true,
                    detail: format!("writable: {}", cache_dir.display()),
                },
                Err(err) => DoctorCheck {
                    name: "cache".into(),
                    ok: false,
                    critical: true,
                    detail: format!("not writable at {}: {err}", cache_dir.display()),
                },
            }
        }
        Err(err) => DoctorCheck {
            name: "cache".into(),
            ok: false,
            critical: true,
            detail: format!("cannot create cache directory: {err}"),
        },
    };
    checks.push(cache_check);

    // accounts / remotes capabilities summary
    let config = config_opt.unwrap_or_default();
    let accounts = match &store_opt {
        Some(store) => merged_accounts(store, &config).unwrap_or_else(|_| config.accounts.clone()),
        None => config.accounts.clone(),
    };
    let mut repo_count = 0usize;
    let mut remote_count = 0usize;
    if let Some(store) = &store_opt {
        if let Ok(repos) = store.list_repositories() {
            repo_count = repos.len();
            remote_count = repos.iter().map(|r| r.remotes.len()).sum();
        }
    }
    let providers: BTreeSet<String> = accounts
        .iter()
        .map(|a| a.provider.as_str().to_string())
        .collect();
    let providers_detail = if providers.is_empty() {
        "none".to_string()
    } else {
        providers.into_iter().collect::<Vec<_>>().join(", ")
    };
    checks.push(DoctorCheck {
        name: "capabilities".into(),
        ok: true,
        critical: false,
        detail: format!(
            "{} account(s) [{}], {} repositories, {} remotes",
            accounts.len(),
            providers_detail,
            repo_count,
            remote_count
        ),
    });

    let ok = checks.iter().all(|c| c.ok || !c.critical);
    let report = DoctorReport { ok, checks };

    if json {
        emit_json(&report)?;
    } else {
        for check in &report.checks {
            println!(
                "{} {}: {}",
                if check.ok { "ok" } else { "FAIL" },
                check.name,
                check.detail
            );
        }
    }
    if !report.ok {
        bail!("doctor found critical failures");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_policy_set_flags() {
        let cli = Cli::try_parse_from([
            "ritlay",
            "--config",
            "/tmp/ritlay.toml",
            "policy",
            "set",
            "demo",
            "--mode",
            "push_only",
            "--auto-create",
            "false",
            "--allow-force-push",
            "true",
        ])
        .unwrap();
        assert_eq!(cli.config.unwrap(), PathBuf::from("/tmp/ritlay.toml"));
        match cli.command {
            Commands::Policy {
                command:
                    PolicyCmd::Set {
                        name,
                        mode,
                        auto_create,
                        allow_force_push,
                        ..
                    },
            } => {
                assert_eq!(name, "demo");
                assert_eq!(mode.as_deref(), Some("push_only"));
                assert_eq!(auto_create, Some(false));
                assert_eq!(allow_force_push, Some(true));
            }
            _ => panic!("wrong command parsed"),
        }
    }

    #[test]
    fn parses_nested_commands() {
        let cli = Cli::try_parse_from(["ritlay", "repo", "ls", "--unmapped", "--json"]).unwrap();
        match cli.command {
            Commands::Repo {
                command: RepoCmd::Ls { unmapped, json },
            } => {
                assert!(unmapped);
                assert!(json);
            }
            _ => panic!("wrong command parsed"),
        }
        let cli = Cli::try_parse_from(["ritlay", "daemon", "status", "--json"]).unwrap();
        assert!(matches!(
            cli.command,
            Commands::Daemon {
                command: DaemonCmd::Status { json: true }
            }
        ));
    }
}
