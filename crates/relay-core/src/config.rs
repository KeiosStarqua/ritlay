use crate::domain::{Account, SyncMode};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Config {
    pub app: AppConfig,
    pub daemon: DaemonConfig,
    pub scheduler: SchedulerConfig,
    pub network: NetworkConfig,
    pub cache: CacheConfig,
    pub accounts: Vec<Account>,
    pub sync_groups: Vec<SyncGroup>,
    pub overrides: Vec<OverrideConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub log_level: String,
    pub offline_mode: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            log_level: "info".into(),
            offline_mode: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DaemonConfig {
    pub max_concurrent_jobs: usize,
    pub shutdown_timeout_secs: u64,
    pub job_lease_secs: u64,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            max_concurrent_jobs: 2,
            shutdown_timeout_secs: 30,
            job_lease_secs: 120,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SchedulerConfig {
    pub discovery_interval: String,
    pub active_interval: String,
    pub normal_interval: String,
    pub inactive_interval: String,
    pub reconciliation_interval: String,
}

impl Default for SchedulerConfig {
    fn default() -> Self {
        Self {
            discovery_interval: "30m".into(),
            active_interval: "5m".into(),
            normal_interval: "30m".into(),
            inactive_interval: "6h".into(),
            reconciliation_interval: "24h".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkConfig {
    pub connect_timeout_secs: u64,
    pub operation_timeout_secs: u64,
    pub retry_limit: u32,
    pub retry_base_secs: u64,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            connect_timeout_secs: 15,
            operation_timeout_secs: 600,
            retry_limit: 5,
            retry_base_secs: 30,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub max_size_gb: u64,
    pub eviction: String,
    pub retain_days: u64,
    pub gc_interval: String,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            max_size_gb: 20,
            eviction: "lru".into(),
            retain_days: 30,
            gc_interval: "7d".into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct RefsConfig {
    pub branches: bool,
    pub tags: bool,
    pub lfs: bool,
}

impl Default for RefsConfig {
    fn default() -> Self {
        Self {
            branches: true,
            tags: true,
            lfs: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SyncGroup {
    pub name: String,
    pub accounts: Vec<String>,
    pub primary: Option<String>,
    pub mode: Option<SyncMode>,
    pub auto_discover: bool,
    pub auto_create: bool,
    pub auto_delete: bool,
    pub force_push: bool,
    pub preserve_visibility: bool,
    pub refs: RefsConfig,
}

impl Default for SyncGroup {
    fn default() -> Self {
        Self {
            name: String::new(),
            accounts: Vec::new(),
            primary: None,
            mode: None,
            auto_discover: true,
            auto_create: true,
            auto_delete: false,
            force_push: false,
            preserve_visibility: true,
            refs: RefsConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct OverrideConfig {
    pub repository: String,
    pub mode: Option<SyncMode>,
    pub priority: Option<String>,
    pub interval: Option<String>,
}

impl Config {
    pub fn load(path: &Path) -> std::result::Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("cannot read config {}: {e}", path.display()))?;
        toml::from_str(&text).map_err(|e| format!("invalid config {}: {e}", path.display()))
    }

    pub fn to_toml(&self) -> std::result::Result<String, String> {
        toml::to_string_pretty(self).map_err(|e| format!("cannot serialize config: {e}"))
    }

    pub fn save(&self, path: &Path) -> std::result::Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create {}: {e}", parent.display()))?;
        }
        let text = self.to_toml()?;
        std::fs::write(path, text).map_err(|e| format!("cannot write {}: {e}", path.display()))
    }

    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| account.id == id)
    }

    pub fn group_for_accounts(&self, left: &str, right: &str) -> Option<&SyncGroup> {
        self.sync_groups.iter().find(|group| {
            group.accounts.iter().any(|a| a == left) && group.accounts.iter().any(|a| a == right)
        })
    }

    pub fn override_for(&self, repository: &str) -> Option<&OverrideConfig> {
        self.overrides
            .iter()
            .find(|entry| entry.repository == repository)
    }
}

pub fn parse_duration_secs(input: &str) -> Result<u64, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("empty duration".into());
    }
    let (digits, multiplier) = match input.chars().last().unwrap() {
        's' => (&input[..input.len() - 1], 1),
        'm' => (&input[..input.len() - 1], 60),
        'h' => (&input[..input.len() - 1], 3600),
        'd' => (&input[..input.len() - 1], 86400),
        _ => (input, 1),
    };
    let value: u64 = digits
        .parse()
        .map_err(|_| format!("invalid duration: {input}"))?;
    Ok(value.saturating_mul(multiplier))
}

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub runtime_dir: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let config_dir = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("ritlay");
        let data_dir = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("ritlay");
        let state_dir = std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/state"))
            .join("ritlay");
        let runtime_dir = std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| state_dir.clone())
            .join("ritlay");
        Self {
            config_dir,
            data_dir,
            state_dir,
            runtime_dir,
        }
    }

    pub fn at(root: &Path) -> Self {
        Self {
            config_dir: root.join("config"),
            data_dir: root.join("data"),
            state_dir: root.join("state"),
            runtime_dir: root.join("run"),
        }
    }

    pub fn config_path(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("relay.db")
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir.join("cache")
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.data_dir.join("snapshots")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.state_dir.join("logs")
    }

    pub fn socket_path(&self) -> PathBuf {
        self.runtime_dir.join("daemon.sock")
    }

    pub fn pid_path(&self) -> PathBuf {
        self.runtime_dir.join("daemon.pid")
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&self.config_dir)?;
        std::fs::create_dir_all(&self.data_dir)?;
        std::fs::create_dir_all(self.data_dir.join("cache"))?;
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::create_dir_all(self.logs_dir())?;
        std::fs::create_dir_all(&self.runtime_dir)?;
        let _ = std::fs::set_permissions(&self.runtime_dir, std::fs::Permissions::from_mode(0o700));
        let _ = std::fs::set_permissions(&self.config_dir, std::fs::Permissions::from_mode(0o700));
        Ok(())
    }
}

pub fn interval(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration_secs("15m").unwrap(), 900);
        assert_eq!(parse_duration_secs("6h").unwrap(), 21600);
        assert_eq!(parse_duration_secs("7d").unwrap(), 604800);
        assert_eq!(parse_duration_secs("45").unwrap(), 45);
        assert!(parse_duration_secs("soon").is_err());
    }

    #[test]
    fn config_roundtrip() {
        let config = Config::default();
        let text = config.to_toml().unwrap();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed.daemon.max_concurrent_jobs, 2);
        assert_eq!(parsed.scheduler.active_interval, "5m");
    }
}
