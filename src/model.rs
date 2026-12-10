use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TargetStatus {
    Healthy,
    Blacklisted,
    Recovering,
    Dead,
    Disabled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetRuntime {
    pub status: TargetStatus,
    #[serde(default)]
    pub blacklist_count: u64,
    #[serde(default)]
    pub recovery_failures: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blacklisted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_check_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_check_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Unix epoch milliseconds when a temporary cooldown expires (e.g. 429).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until_epoch_ms: Option<u64>,
    /// Unix epoch milliseconds used for active health probe scheduling.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_probe_epoch_ms: Option<u64>,
}

impl Default for TargetRuntime {
    fn default() -> Self {
        Self {
            status: TargetStatus::Healthy,
            blacklist_count: 0,
            recovery_failures: 0,
            blacklisted_at: None,
            last_check_at: None,
            next_check_at: None,
            last_error: None,
            cooldown_until_epoch_ms: None,
            next_probe_epoch_ms: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub base_url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    /// Inline key is accepted on input but never serialized back out.
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Target {
    pub id: String,
    pub provider_id: String,
    pub upstream_model: String,
    pub public_model: String,
    #[serde(default = "default_weight")]
    pub weight: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub runtime: TargetRuntime,
}

fn default_weight() -> u32 {
    1
}

fn default_true() -> bool {
    true
}
