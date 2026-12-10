use crate::config::{Config, PoolConfig};
use crate::model::{Provider, Target, TargetRuntime};
use crate::registry::slug;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct RuntimePool {
    pub id: String,
    pub provider_id: String,
    pub public_model: String,
    pub member_target_ids: Vec<String>,
    pub sticky: bool,
    pub strategy: String,
    pub affinity_scope: String,
    pub affinity_header: String,
    pub affinity_ttl: Duration,
}

#[derive(Debug, Clone, Hash, PartialEq, Eq)]
pub struct AffinityKey {
    pub scope: String,
    pub model: String,
    pub session: String,
}

#[derive(Debug, Clone)]
pub struct AffinityEntry {
    pub target_id: String,
    pub last_used: Instant,
}

#[derive(Debug, Default)]
pub struct RouterRuntime {
    pub rr_counters: HashMap<String, usize>,
    pub affinity: HashMap<AffinityKey, AffinityEntry>,
}

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<Config>,
    pub http: reqwest::Client,
    pub providers: Arc<RwLock<HashMap<String, Provider>>>,
    pub targets: Arc<RwLock<HashMap<String, Target>>>,
    pub pools: Arc<RwLock<HashMap<String, RuntimePool>>>,
    pub runtime: Arc<RwLock<RouterRuntime>>,
}

impl AppState {
    pub fn new(config: Config) -> Self {
        let mut providers: HashMap<String, Provider> = HashMap::new();
        let mut targets: HashMap<String, Target> = HashMap::new();
        let mut pools: HashMap<String, RuntimePool> = HashMap::new();

        let global_sticky = config.lb.sticky;
        let global_strategy = if config.lb.algorithm.trim().is_empty() {
            "weighted_round_robin".to_string()
        } else {
            config.lb.algorithm.trim().to_string()
        };
        let global_scope = if config.lb.affinity_scope.trim().is_empty() {
            "session_model".to_string()
        } else {
            config.lb.affinity_scope.trim().to_string()
        };
        let global_header = if config.lb.affinity_header.trim().is_empty() {
            "X-Session-ID".to_string()
        } else {
            config.lb.affinity_header.trim().to_string()
        };
        let global_ttl = parse_duration_ms(&config.lb.affinity_ttl).unwrap_or(30 * 60 * 1000);

        for pc in &config.providers {
            let pid = slug(&pc.name);
            let kind = if pc.kind.is_empty() {
                "openai_compatible".to_string()
            } else {
                pc.kind.clone()
            };

            let provider = Provider {
                id: pid.clone(),
                name: pc.name.clone(),
                kind,
                base_url: pc.base_url.clone(),
                api_key_env: pc.api_key_env.clone(),
                api_key: pc.api_key.clone(),
                extra_headers: pc.extra_headers.clone(),
            };
            providers.insert(pid.clone(), provider);

            for tc in &pc.targets {
                let public_model = tc
                    .public_model
                    .clone()
                    .unwrap_or_else(|| tc.upstream_model.clone());
                let weight = if tc.weight == 0 { 1 } else { tc.weight };
                let api_key_env = tc.api_key_env.clone().or_else(|| pc.api_key_env.clone());
                let api_key = tc.api_key.clone().or_else(|| pc.api_key.clone());
                let tid = deterministic_target_id(
                    &pid,
                    &tc.upstream_model,
                    &public_model,
                    api_key_env.as_deref(),
                    api_key.as_deref(),
                );

                let target = Target {
                    id: tid.clone(),
                    provider_id: pid.clone(),
                    upstream_model: tc.upstream_model.clone(),
                    public_model,
                    weight,
                    enabled: true,
                    api_key_env,
                    api_key,
                    runtime: TargetRuntime::default(),
                };
                targets.insert(tid, target);
            }

            for pool in &pc.pools {
                let public_model = pool.public_model.trim().to_string();
                if public_model.is_empty() {
                    tracing::warn!(provider = %pc.name, "skipping pool with empty public_model");
                    continue;
                }
                let member_target_ids = resolve_pool_member_ids(&pid, pool, &targets);
                if member_target_ids.is_empty() {
                    tracing::warn!(
                        provider = %pc.name,
                        pool = %public_model,
                        source = %pool.members.source_kind(),
                        "pool has no matching member targets"
                    );
                }
                let id = format!("pool_{}_{}", pid, slug(&public_model));
                pools.insert(
                    public_model.clone(),
                    RuntimePool {
                        id,
                        provider_id: pid.clone(),
                        public_model,
                        member_target_ids,
                        sticky: pool.sticky.unwrap_or(global_sticky),
                        strategy: pool
                            .strategy
                            .clone()
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| global_strategy.clone()),
                        affinity_scope: global_scope.clone(),
                        affinity_header: global_header.clone(),
                        affinity_ttl: Duration::from_millis(global_ttl),
                    },
                );
            }
        }

        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());

        Self {
            config: Arc::new(config),
            http,
            providers: Arc::new(RwLock::new(providers)),
            targets: Arc::new(RwLock::new(targets)),
            pools: Arc::new(RwLock::new(pools)),
            runtime: Arc::new(RwLock::new(RouterRuntime::default())),
        }
    }
}

fn deterministic_target_id(
    provider_id: &str,
    upstream_model: &str,
    public_model: &str,
    api_key_env: Option<&str>,
    api_key: Option<&str>,
) -> String {
    // Stable IDs keep affinity/health state coherent across restarts.
    let mut h: u64 = 0xcbf29ce484222325;
    for part in [
        provider_id,
        "\n",
        upstream_model,
        "\n",
        public_model,
        "\n",
        api_key_env.unwrap_or(""),
        "\n",
        api_key.unwrap_or(""),
    ] {
        for b in part.as_bytes() {
            h ^= *b as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
    }
    format!("tgt_{h:016x}")
}

fn resolve_pool_member_ids(
    provider_id: &str,
    pool: &PoolConfig,
    targets: &HashMap<String, Target>,
) -> Vec<String> {
    let source = pool.members.source_kind();
    match source {
        "targets" | "" => {
            let mut ids: Vec<String> = targets
                .values()
                .filter(|t| t.provider_id == provider_id)
                .filter(|t| pool.members.matches(&t.upstream_model, &t.public_model))
                .map(|t| t.id.clone())
                .collect();
            ids.sort();
            ids
        }
        // "discovery" is resolved as: members whose upstream/public model was discovered.
        // In current runtime (config-seeded) this is equivalent to matching configured targets;
        // a future refresh loop can repopulate membership.
        "discovery" => {
            let mut ids: Vec<String> = targets
                .values()
                .filter(|t| t.provider_id == provider_id)
                .filter(|t| pool.members.matches(&t.upstream_model, &t.public_model))
                .map(|t| t.id.clone())
                .collect();
            ids.sort();
            ids
        }
        "explicit" => {
            let mut ids: Vec<String> = targets
                .values()
                .filter(|t| t.provider_id == provider_id)
                .filter(|t| {
                    pool.members.upstream_models.is_empty()
                        || pool
                            .members
                            .upstream_models
                            .iter()
                            .any(|m| m == &t.upstream_model)
                })
                .filter(|t| pool.members.matches(&t.upstream_model, &t.public_model))
                .map(|t| t.id.clone())
                .collect();
            ids.sort();
            ids
        }
        _ => {
            tracing::warn!(source = %source, pool = %pool.public_model, "unknown pool member source; treating as empty");
            Vec::new()
        }
    }
}

pub fn parse_duration_ms(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let (num, mul) = if let Some(n) = t.strip_suffix("ms") {
        (n, 1u64)
    } else if let Some(n) = t.strip_suffix('s') {
        (n, 1000u64)
    } else if let Some(n) = t.strip_suffix('m') {
        (n, 60_000u64)
    } else if let Some(n) = t.strip_suffix('h') {
        (n, 3_600_000u64)
    } else {
        (t, 1000u64)
    };
    let n: u64 = num.trim().parse().ok()?;
    Some(n.saturating_mul(mul))
}
