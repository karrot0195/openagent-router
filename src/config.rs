use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct Config {
    #[serde(skip_serializing_if = "ServerConfig::is_empty")]
    pub server: ServerConfig,
    #[serde(skip_serializing_if = "LbConfig::is_empty")]
    pub lb: LbConfig,
    #[serde(skip_serializing_if = "HealthConfig::is_empty")]
    pub health: HealthConfig,
    #[serde(skip_serializing_if = "PersistenceConfig::is_empty")]
    pub persistence: PersistenceConfig,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub providers: Vec<ProviderConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct ServerConfig {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub caller_keys: Vec<KeyRef>,
}

impl ServerConfig {
    fn is_empty(&self) -> bool {
        self.host.is_empty() && self.port == 0 && self.caller_keys.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct KeyRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct LbConfig {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub algorithm: String,
    #[serde(default)]
    pub sticky: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub affinity_scope: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub affinity_header: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub affinity_ttl: String,
}

impl LbConfig {
    fn is_empty(&self) -> bool {
        self.algorithm.is_empty()
            && !self.sticky
            && self.affinity_scope.is_empty()
            && self.affinity_header.is_empty()
            && self.affinity_ttl.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct HealthConfig {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub check_interval: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub probe_timeout: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub probe_path: String,
    #[serde(default)]
    pub recovery_failure_threshold: u32,
    #[serde(default)]
    pub flap_blacklist_threshold: u32,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub delete_mode: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cooldown_429: String,
    #[serde(skip_serializing_if = "RetryConfig::is_empty")]
    pub retry: RetryConfig,
}

impl HealthConfig {
    fn is_empty(&self) -> bool {
        self.check_interval.is_empty()
            && self.probe_timeout.is_empty()
            && self.probe_path.is_empty()
            && self.recovery_failure_threshold == 0
            && self.flap_blacklist_threshold == 0
            && self.delete_mode.is_empty()
            && self.cooldown_429.is_empty()
            && self.retry.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct RetryConfig {
    #[serde(default)]
    pub max_attempts: u32,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub retry_on: Vec<String>,
}

impl RetryConfig {
    fn is_empty(&self) -> bool {
        self.max_attempts == 0 && self.retry_on.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct PersistenceConfig {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub database: String,
}

impl PersistenceConfig {
    fn is_empty(&self) -> bool {
        self.database.is_empty()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct ProviderConfig {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub discover_models: bool,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_headers: HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<TargetConfig>,
    /// Virtual public models that balance across selected member targets.
    #[serde(default, skip_serializing_if = "Vec::is_empty", alias = "pool_targets")]
    pub pools: Vec<PoolConfig>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct TargetConfig {
    pub upstream_model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    pub weight: u32,
    /// Optional metadata for CLI sorting/display (e.g. USD per 1M tokens).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    /// Optional metadata for CLI sorting/display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intelligence: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct PoolConfig {
    /// Public model name clients request (e.g. "openagent-free:free").
    pub public_model: String,
    /// How pool members are selected.
    #[serde(default)]
    pub members: PoolMembersConfig,
    /// Optional load-balancing strategy override (`weighted_round_robin`, `least_connections`, `random`, `consistent_hash`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// Optional sticky override. Defaults to global `lb.sticky`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sticky: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(default)]
pub struct PoolMembersConfig {
    /// Member source: "targets" (default), "discovery", or "explicit".
    #[serde(skip_serializing_if = "String::is_empty")]
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model_suffix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_model_contains: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_model_suffix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_model_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub public_model_contains: Option<String>,
    /// Explicit upstream model IDs (used when source="explicit"; also works as allowlist).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstream_models: Vec<String>,
}

impl PoolMembersConfig {
    pub fn source_kind(&self) -> &str {
        let s = self.source.trim();
        if s.is_empty() {
            "targets"
        } else {
            s
        }
    }

    pub fn matches(&self, upstream_model: &str, public_model: &str) -> bool {
        if let Some(v) = &self.upstream_model_suffix {
            if !upstream_model.ends_with(v.as_str()) {
                return false;
            }
        }
        if let Some(v) = &self.upstream_model_prefix {
            if !upstream_model.starts_with(v.as_str()) {
                return false;
            }
        }
        if let Some(v) = &self.upstream_model_contains {
            if !upstream_model.contains(v.as_str()) {
                return false;
            }
        }
        if let Some(v) = &self.public_model_suffix {
            if !public_model.ends_with(v.as_str()) {
                return false;
            }
        }
        if let Some(v) = &self.public_model_prefix {
            if !public_model.starts_with(v.as_str()) {
                return false;
            }
        }
        if let Some(v) = &self.public_model_contains {
            if !public_model.contains(v.as_str()) {
                return false;
            }
        }
        if !self.upstream_models.is_empty()
            && !self.upstream_models.iter().any(|m| m == upstream_model)
        {
            return false;
        }
        true
    }
}

fn is_false(v: &bool) -> bool {
    !*v
}
pub fn load(path: &str) -> Result<Config> {
    let text = std::fs::read_to_string(Path::new(path))
        .with_context(|| format!("failed to read config file: {path}"))?;
    let cfg: Config = serde_yaml::from_str(&text)
        .with_context(|| format!("failed to parse YAML config: {path}"))?;
    Ok(cfg)
}

pub fn load_or_default(path: &str) -> Result<Config> {
    let p = Path::new(path);
    if !p.exists() {
        return Ok(Config::default());
    }
    load(path)
}

pub fn save(path: &str, cfg: &Config) -> Result<()> {
    // YAML rewrite does not preserve comments/ordering. This is intentional for
    // CLI-managed config; config.yaml remains the commented reference.
    let p = Path::new(path);
    if let Some(parent) = p.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create config directory: {}", parent.display())
            })?;
        }
    }
    let text = serde_yaml::to_string(cfg).context("failed to serialize config as YAML")?;
    let file_name = p
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("config path has no file name: {path}"))?;
    let tmp_path = p.with_file_name(format!("{}.tmp", file_name.to_string_lossy()));
    std::fs::write(&tmp_path, text)
        .with_context(|| format!("failed to write temp config file: {}", tmp_path.display()))?;
    std::fs::rename(&tmp_path, p)
        .with_context(|| format!("failed to atomically replace config file: {}", p.display()))?;
    Ok(())
}

pub fn normalize_base_url(url: &str) -> String {
    url.trim().trim_end_matches('/').to_string()
}

pub fn resolve_secret(api_key: &Option<String>, api_key_env: &Option<String>) -> Option<String> {
    if let Some(key) = api_key {
        if !key.is_empty() {
            return Some(key.clone());
        }
    }
    let env_name = api_key_env.as_ref()?;
    if env_name.is_empty() {
        return None;
    }
    match std::env::var(env_name) {
        Ok(v) if !v.is_empty() => Some(v),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn load_or_default_missing_returns_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("missing.yaml");
        let cfg = load_or_default(path.to_str().unwrap()).unwrap();
        assert!(cfg.providers.is_empty());
        assert_eq!(cfg.server.port, 0);
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.yaml");
        let mut cfg = Config::default();
        cfg.server.host = "127.0.0.1".into();
        cfg.server.port = 9040;
        cfg.providers.push(ProviderConfig {
            name: "p1".into(),
            kind: "openai_compatible".into(),
            base_url: "https://example.com/v1".into(),
            api_key_env: Some("KEY".into()),
            api_key: None,
            discover_models: false,
            extra_headers: HashMap::new(),
            pools: Vec::new(),
            targets: vec![TargetConfig {
                upstream_model: "m1".into(),
                public_model: Some("m1".into()),
                api_key_env: None,
                api_key: None,
                weight: 1,
                price: None,
                intelligence: None,
            }],
        });
        save(path.to_str().unwrap(), &cfg).unwrap();
        let loaded = load(path.to_str().unwrap()).unwrap();
        assert_eq!(loaded.server.host, "127.0.0.1");
        assert_eq!(loaded.server.port, 9040);
        assert_eq!(loaded.providers.len(), 1);
        assert_eq!(loaded.providers[0].name, "p1");
        assert_eq!(loaded.providers[0].targets.len(), 1);
        assert_eq!(loaded.providers[0].targets[0].upstream_model, "m1");

        // atomic save should not leave temp file behind
        let tmp = dir.path().join("config.yaml.tmp");
        assert!(!tmp.exists());
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("providers:"));
    }

    #[test]
    fn resolve_secret_prefers_inline_then_env() {
        let inline = Some("inline".to_string());
        let env_name = "OAR_TEST_SECRET_12345".to_string();
        // SAFETY: test-only env var manipulation.
        unsafe {
            std::env::set_var(&env_name, "from-env");
        }
        assert_eq!(
            resolve_secret(&inline, &Some(env_name.clone())),
            Some("inline".to_string())
        );
        assert_eq!(
            resolve_secret(&None, &Some(env_name.clone())),
            Some("from-env".to_string())
        );
        unsafe {
            std::env::remove_var(&env_name);
        }
        assert_eq!(resolve_secret(&None, &Some(env_name)), None);
    }
}
