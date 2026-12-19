use anyhow::{Context, Result, anyhow, bail};
use relay_core::config::Config;
use relay_core::domain::{
    Account, LOCAL_ONLY_CREDENTIAL, ProviderKind, RemoteRepository, SyncPolicy, Visibility,
};
use relay_store::Store;
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

#[derive(Debug, Clone, Serialize)]
pub struct LocalGitRemote {
    pub name: String,
    pub fetch_url: String,
    pub push_url: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct LocalRepoInfo {
    pub path: String,
    pub name: String,
    pub default_branch: Option<String>,
    pub remotes: Vec<LocalGitRemote>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RegisterReport {
    pub name: String,
    pub path: String,
    pub repository_id: String,
    pub created: bool,
    pub remotes: Vec<RemoteRepository>,
    pub local_remotes: Vec<LocalGitRemote>,
}

#[derive(Debug, Clone)]
struct ParsedRemoteUrl {
    provider: ProviderKind,
    namespace: String,
    name: String,
    url: String,
}

#[derive(Debug, Clone)]
struct RemoteSpec {
    provider: ProviderKind,
    namespace: String,
    name: String,
    clone_url: String,
    push_url: String,
    local_remote: String,
}

fn run_git(path: &Path, args: &[&str]) -> Result<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(path)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .with_context(|| format!("failed to run git in {}", path.display()))
}

pub fn inspect_local_repo(path: &Path) -> Result<LocalRepoInfo> {
    let check = run_git(path, &["rev-parse", "--git-dir"])?;
    if !check.status.success() {
        bail!(
            "not a git repository: {} ({})",
            path.display(),
            String::from_utf8_lossy(&check.stderr).trim()
        );
    }

    let top = run_git(path, &["rev-parse", "--show-toplevel"])?;
    let absolute = if top.status.success() {
        Path::new(String::from_utf8_lossy(&top.stdout).trim()).to_path_buf()
    } else {
        std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
    };
    let dir_name = absolute
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.trim_end_matches(".git").to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("cannot derive repository name from {}", absolute.display()))?;

    let branch = run_git(path, &["symbolic-ref", "--short", "HEAD"])?;
    let default_branch = branch
        .status
        .success()
        .then(|| String::from_utf8_lossy(&branch.stdout).trim().to_string())
        .filter(|s| !s.is_empty());

    let config = run_git(
        path,
        &[
            "config",
            "--local",
            "--get-regexp",
            r"^remote\..*\.(url|pushurl)$",
        ],
    )?;
    let mut remotes: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
    if config.status.success() {
        for line in String::from_utf8_lossy(&config.stdout).lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let (key, value) = line
                .split_once(' ')
                .ok_or_else(|| anyhow!("unexpected git config line: {line}"))?;
            let value = value.trim().to_string();
            let rest = key
                .strip_prefix("remote.")
                .ok_or_else(|| anyhow!("unexpected git config key: {key}"))?;
            let (name, is_push) = if let Some(name) = rest.strip_suffix(".pushurl") {
                (name, true)
            } else if let Some(name) = rest.strip_suffix(".url") {
                (name, false)
            } else {
                bail!("unexpected git remote key: {key}");
            };
            let entry = remotes.entry(name.to_string()).or_default();
            if is_push {
                if entry.1.replace(value).is_some() {
                    bail!("remote {name} has multiple pushurl entries; only one is supported");
                }
            } else if entry.0.replace(value).is_some() {
                bail!("remote {name} has multiple url entries; only one is supported");
            }
        }
    } else if config.status.code() != Some(1) {
        bail!(
            "failed to read git remotes in {}: {}",
            path.display(),
            String::from_utf8_lossy(&config.stderr).trim()
        );
    }

    let mut list = Vec::with_capacity(remotes.len());
    for (name, (fetch, push)) in remotes {
        let fetch_url = fetch.ok_or_else(|| {
            anyhow!("remote {name} has a pushurl but no fetch url; configure `git remote add {name} <url>`")
        })?;
        list.push(LocalGitRemote {
            name,
            fetch_url,
            push_url: push,
        });
    }

    Ok(LocalRepoInfo {
        path: absolute.display().to_string(),
        name: dir_name,
        default_branch,
        remotes: list,
    })
}

fn split_remote_url(url: &str) -> Result<(String, Vec<String>), String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("empty remote URL".into());
    }
    let (authority, path) = if let Some(idx) = trimmed.find("://") {
        let rest = &trimmed[idx + 3..];
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        (authority, path.to_string())
    } else if let Some((left, right)) = trimmed.split_once(':') {
        if left.contains('@') && !left.contains('/') {
            (left, right.trim_start_matches('/').to_string())
        } else {
            return Err(format!("unsupported remote URL: {trimmed}"));
        }
    } else {
        return Err(format!(
            "unsupported remote URL: {trimmed} (expected an SSH or HTTPS git URL)"
        ));
    };

    if let Some((userinfo, _)) = authority.rsplit_once('@') {
        if userinfo.contains(':') {
            return Err(
                "remote URL embeds credentials; use SSH or a git credential helper instead".into(),
            );
        }
        if userinfo.is_empty() {
            return Err(format!("invalid remote URL: {trimmed}"));
        }
    }
    let hostpart = authority.rsplit('@').next().unwrap_or(authority);
    let host = if hostpart.starts_with('[') {
        hostpart
            .split(']')
            .next()
            .map(|s| format!("{s}]"))
            .unwrap_or_default()
    } else {
        hostpart.split(':').next().unwrap_or(hostpart).to_string()
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("remote URL has no host: {trimmed}"));
    }
    let mut segments: Vec<String> = path
        .split('/')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if segments.is_empty() {
        return Err(format!("remote URL has no repository path: {trimmed}"));
    }
    if let Some(last) = segments.last_mut() {
        let stripped = last.trim_end_matches(".git").to_string();
        if stripped.is_empty() {
            return Err(format!(
                "remote URL has an empty repository name: {trimmed}"
            ));
        }
        *last = stripped;
    }
    Ok((host, segments))
}

fn parse_remote_url(url: &str, fallback_name: &str) -> Result<ParsedRemoteUrl> {
    let (host, segments) = split_remote_url(url).map_err(|e| anyhow!(e))?;
    let url = url.trim().to_string();
    if host == "github.com" || host == "www.github.com" {
        if segments.len() < 2 {
            bail!("GitHub remote URL must include owner/repo: {url}");
        }
        return Ok(ParsedRemoteUrl {
            provider: ProviderKind::GitHub,
            namespace: segments[0].clone(),
            name: segments[1].clone(),
            url,
        });
    }
    if host.contains("tangled") {
        if segments.len() >= 2 {
            return Ok(ParsedRemoteUrl {
                provider: ProviderKind::Tangled,
                namespace: segments[0].clone(),
                name: segments[1].clone(),
                url,
            });
        }
        return Ok(ParsedRemoteUrl {
            provider: ProviderKind::Tangled,
            namespace: String::new(),
            name: fallback_name.to_string(),
            url,
        });
    }
    let namespace = if segments.len() >= 2 {
        segments[0].clone()
    } else {
        String::new()
    };
    Ok(ParsedRemoteUrl {
        provider: ProviderKind::Generic,
        namespace,
        name: segments
            .last()
            .cloned()
            .unwrap_or_else(|| fallback_name.to_string()),
        url,
    })
}

fn is_local_git_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("file://")
        || trimmed.starts_with('/')
        || trimmed.starts_with("./")
        || trimmed.starts_with("../")
        || trimmed.starts_with("~/")
}

fn add_spec(specs: &mut Vec<RemoteSpec>, spec: RemoteSpec) -> Result<()> {
    if let Some(existing) = specs
        .iter()
        .find(|existing| existing.provider == spec.provider)
    {
        if existing.namespace.eq_ignore_ascii_case(&spec.namespace)
            && existing.name.eq_ignore_ascii_case(&spec.name)
        {
            return Ok(());
        }
        bail!(
            "local remotes {} and {} both map to provider {}; ritlay supports one remote per provider per repository (set a pushurl on one remote or use two providers)",
            existing.local_remote,
            spec.local_remote,
            spec.provider
        );
    }
    specs.push(spec);
    Ok(())
}

fn account_matches(account: &Account, namespace: &str) -> bool {
    if namespace.is_empty() {
        return false;
    }
    [account.namespace.as_deref(), account.handle.as_deref()]
        .into_iter()
        .flatten()
        .any(|value| value.eq_ignore_ascii_case(namespace))
}

fn choose_or_create_account(
    store: &Store,
    accounts: &mut Vec<Account>,
    spec: &RemoteSpec,
) -> Result<String> {
    if let Some(account) = accounts
        .iter()
        .find(|account| account.provider == spec.provider && account.is_local_only())
    {
        return Ok(account.id.clone());
    }
    if let Some(account) = accounts.iter().find(|account| {
        account.provider == spec.provider
            && !account.is_local_only()
            && account_matches(account, &spec.namespace)
    }) {
        return Ok(account.id.clone());
    }
    let non_local: Vec<&Account> = accounts
        .iter()
        .filter(|account| account.provider == spec.provider && !account.is_local_only())
        .collect();
    if non_local.len() == 1 && non_local[0].namespace.is_none() && non_local[0].handle.is_none() {
        return Ok(non_local[0].id.clone());
    }

    let base = format!("local-{}", spec.provider.as_str());
    let mut id = base.clone();
    let mut suffix = 2;
    while accounts.iter().any(|account| account.id == id) {
        id = format!("{base}-{suffix}");
        suffix += 1;
    }
    let account = Account {
        id: id.clone(),
        provider: spec.provider,
        namespace: None,
        handle: None,
        credential_ref: Some(LOCAL_ONLY_CREDENTIAL.to_string()),
    };
    store.upsert_account(&account)?;
    accounts.push(account);
    Ok(id)
}

pub fn register_local_repo(
    store: &Store,
    config: &Config,
    accounts: &[Account],
    path: &Path,
    name_override: Option<&str>,
) -> Result<RegisterReport> {
    let info = inspect_local_repo(path)?;
    let name = match name_override {
        Some(name) if !name.trim().is_empty() => name.trim().to_string(),
        Some(_) => bail!("--name cannot be empty"),
        None => info.name.clone(),
    };
    if info.remotes.is_empty() {
        bail!(
            "local repository {} has no git remotes; add one with `git remote add origin <url>` first",
            info.path
        );
    }

    let mut specs: Vec<RemoteSpec> = Vec::new();
    for local_remote in &info.remotes {
        if is_local_git_url(&local_remote.fetch_url) {
            continue;
        }
        let fetch = parse_remote_url(&local_remote.fetch_url, &name)?;
        let push_url = local_remote
            .push_url
            .clone()
            .filter(|url| !is_local_git_url(url))
            .unwrap_or_else(|| local_remote.fetch_url.clone());
        let push = parse_remote_url(&push_url, &name)?;
        if fetch.provider == push.provider {
            if fetch.namespace != push.namespace || !fetch.name.eq_ignore_ascii_case(&push.name) {
                bail!(
                    "local remote {} maps fetch and push to different {} repositories ({} vs {}); use matching URLs or configure one remote per provider",
                    local_remote.name,
                    fetch.provider,
                    fetch.name,
                    push.name
                );
            }
            add_spec(
                &mut specs,
                RemoteSpec {
                    provider: fetch.provider,
                    namespace: fetch.namespace,
                    name: fetch.name,
                    clone_url: fetch.url,
                    push_url: push.url,
                    local_remote: local_remote.name.clone(),
                },
            )?;
        } else {
            add_spec(
                &mut specs,
                RemoteSpec {
                    provider: fetch.provider,
                    namespace: fetch.namespace.clone(),
                    name: fetch.name.clone(),
                    clone_url: fetch.url.clone(),
                    push_url: fetch.url,
                    local_remote: local_remote.name.clone(),
                },
            )?;
            add_spec(
                &mut specs,
                RemoteSpec {
                    provider: push.provider,
                    namespace: push.namespace,
                    name: push.name,
                    clone_url: push_url.clone(),
                    push_url,
                    local_remote: local_remote.name.clone(),
                },
            )?;
        }
    }

    if specs.is_empty() {
        bail!(
            "local repository {} has no supported provider remotes; local path/file remotes are skipped",
            info.path
        );
    }

    let mut accounts_vec = accounts.to_vec();
    let existing = store.find_repository_by_name(&name)?;
    let mut remotes: Vec<RemoteRepository> = Vec::new();
    for spec in &specs {
        let account_id = if let Some(repo) = &existing {
            if let Some(remote) = repo.remotes.iter().find(|r| r.provider == spec.provider) {
                if remote.namespace.eq_ignore_ascii_case(&spec.namespace)
                    && remote.name.eq_ignore_ascii_case(&spec.name)
                {
                    remote.account_id.clone()
                } else {
                    bail!(
                        "repository {} already has a {} remote ({}/{}); run `ritlay repo unlink {} --provider {}` or choose another --name",
                        repo.name,
                        spec.provider,
                        remote.namespace,
                        remote.name,
                        repo.name,
                        spec.provider
                    );
                }
            } else {
                choose_or_create_account(store, &mut accounts_vec, spec)?
            }
        } else {
            choose_or_create_account(store, &mut accounts_vec, spec)?
        };
        let namespace = if spec.namespace.is_empty() {
            accounts_vec
                .iter()
                .find(|account| account.id == account_id)
                .and_then(|account| account.namespace.clone().or_else(|| account.handle.clone()))
                .unwrap_or_default()
        } else {
            spec.namespace.clone()
        };
        let external_id = if namespace.is_empty() {
            format!("local:{}/{}", spec.provider.as_str(), spec.name)
        } else {
            format!("local:{namespace}/{}", spec.name)
        };
        remotes.push(RemoteRepository {
            account_id,
            provider: spec.provider,
            external_id,
            namespace,
            name: spec.name.clone(),
            clone_url: spec.clone_url.clone(),
            push_url: spec.push_url.clone(),
            description: None,
            private: false,
            default_branch: info.default_branch.clone(),
        });
    }

    let created;
    let repository_id;
    if let Some(repo) = existing {
        repository_id = repo.id;
        created = false;
        for remote in &remotes {
            store.upsert_remote(&repository_id, remote)?;
        }
    } else {
        let mut policy = SyncPolicy {
            auto_create: false,
            ..SyncPolicy::default()
        };
        if let Some(override_cfg) = config.override_for(&name) {
            if let Some(mode) = override_cfg.mode {
                policy.mode = mode;
            }
        }
        let repo = store.create_repository(&name, None, Visibility::Public, &policy)?;
        repository_id = repo.id;
        created = true;
        for remote in &remotes {
            store.upsert_remote(&repository_id, remote)?;
        }
    }

    let repo = store
        .get_repository(&repository_id)?
        .ok_or_else(|| anyhow!("repository disappeared after registration"))?;
    let payload = serde_json::json!({
        "path": info.path,
        "created": created,
        "remotes": repo.remotes,
    })
    .to_string();
    store.record_event("repository.registered", Some(&repository_id), &payload)?;

    Ok(RegisterReport {
        name: repo.name,
        path: info.path,
        repository_id,
        created,
        remotes: repo.remotes,
        local_remotes: info.remotes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_github_https_and_ssh() {
        let https = parse_remote_url("https://github.com/KeiosStarqua/kirector.git", "x").unwrap();
        assert_eq!(https.provider, ProviderKind::GitHub);
        assert_eq!(https.namespace, "KeiosStarqua");
        assert_eq!(https.name, "kirector");

        let ssh = parse_remote_url("git@github.com:KeiosStarqua/kirector.git", "x").unwrap();
        assert_eq!(ssh.provider, ProviderKind::GitHub);
        assert_eq!(ssh.namespace, "KeiosStarqua");
        assert_eq!(ssh.name, "kirector");

        let scheme =
            parse_remote_url("ssh://git@github.com:22/KeiosStarqua/kirector.git", "x").unwrap();
        assert_eq!(scheme.provider, ProviderKind::GitHub);
        assert_eq!(scheme.namespace, "KeiosStarqua");
        assert_eq!(scheme.name, "kirector");
    }

    #[test]
    fn parses_tangled_knot_url() {
        let parsed = parse_remote_url(
            "https://knot1.tangled.sh/taquangkhoi.tngl.sh/kirector",
            "fallback",
        )
        .unwrap();
        assert_eq!(parsed.provider, ProviderKind::Tangled);
        assert_eq!(parsed.namespace, "taquangkhoi.tngl.sh");
        assert_eq!(parsed.name, "kirector");

        let permalink = parse_remote_url("https://tangled.org/did:plc:abc123", "kirector").unwrap();
        assert_eq!(permalink.provider, ProviderKind::Tangled);
        assert_eq!(permalink.namespace, "");
        assert_eq!(permalink.name, "kirector");
    }

    #[test]
    fn parses_generic_and_rejects_credentials() {
        let generic = parse_remote_url("https://git.example.org/team/tool.git", "x").unwrap();
        assert_eq!(generic.provider, ProviderKind::Generic);
        assert_eq!(generic.namespace, "team");
        assert_eq!(generic.name, "tool");

        let err = parse_remote_url("https://user:token@github.com/a/b.git", "x").unwrap_err();
        assert!(err.to_string().contains("embeds credentials"));
        assert!(parse_remote_url("not a url", "x").is_err());
    }

    #[test]
    fn ignores_duplicate_provider_repository_and_local_remotes() {
        let mut specs = Vec::new();
        let origin = RemoteSpec {
            provider: ProviderKind::Tangled,
            namespace: "alice.tngl.sh".into(),
            name: "tool".into(),
            clone_url: "https://knot1.tangled.sh/alice.tngl.sh/tool".into(),
            push_url: "https://knot1.tangled.sh/alice.tngl.sh/tool".into(),
            local_remote: "origin".into(),
        };
        add_spec(&mut specs, origin.clone()).unwrap();
        add_spec(
            &mut specs,
            RemoteSpec {
                local_remote: "tangled".into(),
                ..origin
            },
        )
        .unwrap();
        assert_eq!(specs.len(), 1);
        assert!(is_local_git_url("/tmp/local.git"));
        assert!(is_local_git_url("../local.git"));
        assert!(is_local_git_url("file:///tmp/local.git"));
        assert!(!is_local_git_url("git@github.com:a/b.git"));
    }

    #[test]
    fn rejects_two_local_remotes_same_provider() {
        let mut specs = Vec::new();
        add_spec(
            &mut specs,
            RemoteSpec {
                provider: ProviderKind::GitHub,
                namespace: "a".into(),
                name: "one".into(),
                clone_url: "https://github.com/a/one.git".into(),
                push_url: "https://github.com/a/one.git".into(),
                local_remote: "origin".into(),
            },
        )
        .unwrap();
        let err = add_spec(
            &mut specs,
            RemoteSpec {
                provider: ProviderKind::GitHub,
                namespace: "a".into(),
                name: "two".into(),
                clone_url: "https://github.com/a/two.git".into(),
                push_url: "https://github.com/a/two.git".into(),
                local_remote: "github".into(),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("one remote per provider"));
    }
}
