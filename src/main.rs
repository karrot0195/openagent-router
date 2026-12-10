mod cli;
mod config;
mod model;
mod registry;
mod state;

use anyhow::{anyhow, Context, Result};
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{header, HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use clap::Parser;
use serde_json::{json, Value};

use crate::cli::{Cli, Command, ModelCommand, ProviderCommand};
use crate::config::{normalize_base_url, resolve_secret, ProviderConfig, TargetConfig};
use crate::model::{Target, TargetStatus};
use crate::registry::TargetSelector;
use crate::state::{parse_duration_ms, AffinityEntry, AffinityKey, AppState, RuntimePool};
use std::collections::HashSet;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let config_path = cli.config.clone();

    match cli.command.unwrap_or(Command::Serve) {
        Command::Serve => run_server(&config_path).await,
        Command::Provider { action } => run_provider_command(&config_path, action).await,
        Command::Model { action } => run_model_command(&config_path, action),
    }
}

async fn run_server(config_path: &str) -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let config = config::load(config_path)?;
    let host = if config.server.host.is_empty() {
        "0.0.0.0".to_string()
    } else {
        config.server.host.clone()
    };
    let port = if config.server.port == 0 {
        9040
    } else {
        config.server.port
    };
    let addr = format!("{host}:{port}");

    let state = AppState::new(config);
    spawn_health_loop(state.clone());

    let app = Router::new()
        .route("/healthz", get(healthz))
        .route("/v1/models", get(list_models))
        .route("/v1/chat/completions", post(proxy_chat_completions))
        .layer(middleware::from_fn(log_requests))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&addr).await?;
    tracing::info!(
        "openagent-router listening on http://{addr} (agent API: /v1/models, /v1/chat/completions; manage providers/models via CLI)"
    );
    axum::serve(listener, app).await?;
    Ok(())
}

async fn run_provider_command(config_path: &str, action: ProviderCommand) -> Result<()> {
    let mut cfg = config::load_or_default(config_path)?;
    match action {
        ProviderCommand::Add {
            name,
            base_url,
            kind,
            api_key_env,
            api_key,
            discover_models,
        } => {
            let provider = ProviderConfig {
                name: name.clone(),
                kind,
                base_url,
                api_key_env,
                api_key,
                discover_models: false,
                extra_headers: Default::default(),
                targets: Vec::new(),
                pools: Vec::new(),
            };
            registry::add_provider(&mut cfg, provider)?;
            let mut discovered = 0usize;
            if discover_models {
                let p = registry::find_provider_mut(&mut cfg, &name)
                    .context("provider disappeared after add")?;
                let http = reqwest::Client::builder()
                    .timeout(std::time::Duration::from_secs(15))
                    .build()
                    .unwrap_or_else(|_| reqwest::Client::new());
                let ids = registry::discover_models(p, &http).await?;
                discovered = registry::merge_discovered_targets(p, &ids);
            }
            config::save(config_path, &cfg)?;
            if discover_models {
                println!(
                    "provider added: {} (discovered {} model targets)",
                    name, discovered
                );
            } else {
                println!("provider added: {}", name);
            }
            println!("restart openagent-router to apply config changes");
        }
        ProviderCommand::List => {
            if cfg.providers.is_empty() {
                println!("no providers configured");
            } else {
                let mut rows: Vec<Vec<String>> = Vec::new();
                for p in &cfg.providers {
                    let id = registry::provider_id(&p.name);
                    let key = p
                        .api_key_env
                        .as_deref()
                        .map(|e| e.to_string())
                        .unwrap_or_else(|| {
                            if p.api_key.is_some() {
                                "<inline>".to_string()
                            } else {
                                "<none>".to_string()
                            }
                        });
                    rows.push(vec![
                        id,
                        p.name.clone(),
                        if p.kind.is_empty() {
                            "openai_compatible".to_string()
                        } else {
                            p.kind.clone()
                        },
                        p.base_url.clone(),
                        key,
                        p.targets.len().to_string(),
                    ]);
                }
                print_table(
                    &["ID", "NAME", "TYPE", "BASE URL", "API KEY ENV", "TARGETS"],
                    rows,
                );
            }
        }
        ProviderCommand::Show { name } => {
            let p = registry::find_provider(&cfg, &name)
                .ok_or_else(|| anyhow!("provider not found: {name}"))?;
            let id = registry::provider_id(&p.name);
            println!("id: {}", id);
            println!("name: {}", p.name);
            println!(
                "type: {}",
                if p.kind.is_empty() {
                    "openai_compatible"
                } else {
                    &p.kind
                }
            );
            println!("base_url: {}", p.base_url);
            println!(
                "api_key_env: {}",
                p.api_key_env.as_deref().unwrap_or("<none>")
            );
            println!(
                "api_key: {}",
                if p.api_key.is_some() {
                    "<inline-set>"
                } else {
                    "<none>"
                }
            );
            println!("targets: {}", p.targets.len());
            for t in &p.targets {
                println!(
                    "  - upstream_model={}\tpublic_model={}\tweight={}\tapi_key_env={}",
                    t.upstream_model,
                    registry::target_public_model(t),
                    if t.weight == 0 { 1 } else { t.weight },
                    t.api_key_env.as_deref().unwrap_or("<inherit>")
                );
            }
        }
        ProviderCommand::Remove { name } => {
            let (removed, removed_targets) = registry::remove_provider(&mut cfg, &name)?;
            config::save(config_path, &cfg)?;
            println!(
                "provider removed: {} (removed {} target(s))",
                removed.name, removed_targets
            );
            println!("restart openagent-router to apply config changes");
        }
        ProviderCommand::Discover { name, filters } => {
            let filter_specs = parse_model_filters(&filters)?;
            let p = registry::find_provider_mut(&mut cfg, &name)
                .ok_or_else(|| anyhow!("provider not found: {name}"))?;
            let http = reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            let mut ids = registry::discover_models(p, &http).await?;
            let total_discovered = ids.len();
            if !filter_specs.is_empty() {
                ids.retain(|id| {
                    let candidate = TargetConfig {
                        upstream_model: id.clone(),
                        public_model: Some(id.clone()),
                        api_key_env: None,
                        api_key: None,
                        weight: 1,
                        price: None,
                        intelligence: None,
                    };
                    model_matches_filters(p, &candidate, &filter_specs)
                });
            }
            let added = registry::merge_discovered_targets(p, &ids);
            config::save(config_path, &cfg)?;
            if filter_specs.is_empty() {
                println!(
                    "discovered {} model(s) from provider '{}', added {} new target(s)",
                    total_discovered, name, added
                );
            } else {
                println!(
                    "discovered {} model(s) from provider '{}', {} matched filter(s), added {} new target(s)",
                    total_discovered,
                    name,
                    ids.len(),
                    added
                );
            }
            println!("restart openagent-router to apply config changes");
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
struct ModelFilter {
    field: ModelFilterField,
    value: String,
}

#[derive(Debug, Clone, Copy)]
enum ModelFilterField {
    Name,
    PublicModel,
    UpstreamModel,
    Provider,
    ApiKeyEnv,
}

fn parse_model_filters(specs: &[String]) -> Result<Vec<ModelFilter>> {
    let mut filters = Vec::new();
    for spec in specs {
        let (raw_key, raw_value) = if let Some((k, v)) = spec.split_once('=') {
            (k.trim().to_string(), v.trim().to_string())
        } else {
            // Shorthand: `--filter :free` behaves like `name=:free`.
            ("name".to_string(), spec.trim().to_string())
        };
        let key = raw_key.to_ascii_lowercase().replace('_', "-");
        let value = raw_value.to_ascii_lowercase();
        if value.is_empty() {
            anyhow::bail!("invalid filter '{}': value cannot be empty", spec);
        }
        let field = match key.as_str() {
            "name" | "model" => ModelFilterField::Name,
            "public-model" | "public" => ModelFilterField::PublicModel,
            "upstream-model" | "upstream" => ModelFilterField::UpstreamModel,
            "provider" => ModelFilterField::Provider,
            "api-key-env" | "key" => ModelFilterField::ApiKeyEnv,
            _ => anyhow::bail!(
                "unknown filter key '{}'; supported: name, public-model, upstream-model, provider, api-key-env",
                raw_key
            ),
        };
        filters.push(ModelFilter { field, value });
    }
    Ok(filters)
}

fn model_matches_filters(
    provider: &ProviderConfig,
    target: &TargetConfig,
    filters: &[ModelFilter],
) -> bool {
    filters.iter().all(|f| {
        let haystack = match f.field {
            ModelFilterField::Name => format!(
                "{}\n{}",
                registry::target_public_model(target),
                target.upstream_model
            ),
            ModelFilterField::PublicModel => registry::target_public_model(target).to_string(),
            ModelFilterField::UpstreamModel => target.upstream_model.clone(),
            ModelFilterField::Provider => provider.name.clone(),
            ModelFilterField::ApiKeyEnv => target
                .api_key_env
                .clone()
                .unwrap_or_else(|| "<inherit>".to_string()),
        };
        haystack.to_ascii_lowercase().contains(&f.value)
    })
}
#[derive(Debug, Clone, Copy)]
struct SortKey {
    field: SortField,
    desc: bool,
}

#[derive(Debug, Clone, Copy)]
enum SortField {
    Provider,
    PublicModel,
    UpstreamModel,
    Weight,
    ApiKeyEnv,
    Price,
    Intelligence,
}

fn parse_sort_keys(spec: &str) -> Result<Vec<SortKey>> {
    let mut keys = Vec::new();
    for raw in spec.split(',') {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let (name, dir) = match token.split_once(':') {
            Some((n, d)) => (n.trim(), Some(d.trim().to_ascii_lowercase())),
            None => (token, None),
        };
        let field = match name.to_ascii_lowercase().replace('_', "-").as_str() {
            "provider" => SortField::Provider,
            "public-model" | "public" | "model" => SortField::PublicModel,
            "upstream-model" | "upstream" => SortField::UpstreamModel,
            "weight" => SortField::Weight,
            "api-key-env" | "key" => SortField::ApiKeyEnv,
            "price" => SortField::Price,
            "intelligence" | "intel" | "quality" => SortField::Intelligence,
            _ => anyhow::bail!(
                "unknown sort key '{}'; supported: provider, public-model, upstream-model, weight, api-key-env, price, intelligence",
                name
            ),
        };
        let desc = match dir.as_deref() {
            None | Some("asc") => false,
            Some("desc") => true,
            Some(other) => anyhow::bail!("invalid sort direction '{}' (use asc or desc)", other),
        };
        keys.push(SortKey { field, desc });
    }
    if keys.is_empty() {
        keys.push(SortKey {
            field: SortField::Provider,
            desc: false,
        });
        keys.push(SortKey {
            field: SortField::PublicModel,
            desc: false,
        });
    }
    Ok(keys)
}

fn compare_targets(
    pa: &ProviderConfig,
    ta: &TargetConfig,
    pb: &ProviderConfig,
    tb: &TargetConfig,
    keys: &[SortKey],
) -> std::cmp::Ordering {
    for key in keys {
        let ord = match key.field {
            SortField::Provider => pa
                .name
                .to_ascii_lowercase()
                .cmp(&pb.name.to_ascii_lowercase()),
            SortField::PublicModel => registry::target_public_model(ta)
                .to_ascii_lowercase()
                .cmp(&registry::target_public_model(tb).to_ascii_lowercase()),
            SortField::UpstreamModel => ta
                .upstream_model
                .to_ascii_lowercase()
                .cmp(&tb.upstream_model.to_ascii_lowercase()),
            SortField::Weight => {
                let wa = if ta.weight == 0 { 1 } else { ta.weight };
                let wb = if tb.weight == 0 { 1 } else { tb.weight };
                wa.cmp(&wb)
            }
            SortField::ApiKeyEnv => ta.api_key_env.cmp(&tb.api_key_env),
            SortField::Price => compare_optional_f64(ta.price, tb.price, key.desc),
            SortField::Intelligence => {
                compare_optional_f64(ta.intelligence, tb.intelligence, key.desc)
            }
        };
        let ord = match key.field {
            // Missing numeric metadata always sorts last.
            SortField::Price | SortField::Intelligence => ord,
            _ => {
                if key.desc {
                    ord.reverse()
                } else {
                    ord
                }
            }
        };
        if ord != std::cmp::Ordering::Equal {
            return ord;
        }
    }
    pa.name
        .cmp(&pb.name)
        .then_with(|| registry::target_public_model(ta).cmp(registry::target_public_model(tb)))
        .then_with(|| ta.upstream_model.cmp(&tb.upstream_model))
}

fn compare_optional_f64(a: Option<f64>, b: Option<f64>, desc: bool) -> std::cmp::Ordering {
    match (a, b) {
        (Some(x), Some(y)) => {
            let ord = x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal);
            if desc {
                ord.reverse()
            } else {
                ord
            }
        }
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    }
}

fn format_optional_f64(v: Option<f64>) -> String {
    match v {
        Some(n) => {
            if (n.fract()).abs() < 0.000_000_1 {
                format!("{:.0}", n)
            } else {
                format!("{:.4}", n)
                    .trim_end_matches('0')
                    .trim_end_matches('.')
                    .to_string()
            }
        }
        None => "-".to_string(),
    }
}
fn print_table(headers: &[&str], rows: Vec<Vec<String>>) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.chars().count());
            }
        }
    }

    let mut header_line = String::new();
    for (i, h) in headers.iter().enumerate() {
        if i > 0 {
            header_line.push_str("  ");
        }
        header_line.push_str(&format!("{:<width$}", h, width = widths[i]));
    }
    println!("{}", header_line);

    let mut sep_line = String::new();
    for (i, w) in widths.iter().enumerate() {
        if i > 0 {
            sep_line.push_str("  ");
        }
        sep_line.push_str(&"-".repeat(*w));
    }
    println!("{}", sep_line);

    for row in rows {
        let mut line = String::new();
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                line.push_str("  ");
            }
            let width = widths.get(i).copied().unwrap_or(0);
            line.push_str(&format!("{:<width$}", cell, width = width));
        }
        println!("{}", line);
    }
}
fn run_model_command(config_path: &str, action: ModelCommand) -> Result<()> {
    let mut cfg = config::load_or_default(config_path)?;
    match action {
        ModelCommand::Add {
            provider,
            upstream_model,
            public_model,
            api_key_env,
            api_key,
            weight,
            price,
            intelligence,
        } => {
            let target = TargetConfig {
                upstream_model: upstream_model.clone(),
                public_model,
                api_key_env,
                api_key,
                weight,
                price,
                intelligence,
            };
            registry::add_target(&mut cfg, &provider, target)?;
            config::save(config_path, &cfg)?;
            println!(
                "model target added: provider={} upstream_model={}",
                provider, upstream_model
            );
            println!("restart openagent-router to apply config changes");
        }
        ModelCommand::List {
            provider,
            filters,
            sort,
        } => {
            let mut rows = registry::list_targets(&cfg, provider.as_deref());
            let filter_specs = parse_model_filters(&filters)?;
            if !filter_specs.is_empty() {
                rows.retain(|(p, t)| model_matches_filters(p, t, &filter_specs));
            }
            if rows.is_empty() {
                println!("no model targets configured");
            } else {
                let sort_keys = parse_sort_keys(&sort)?;
                rows.sort_by(|(pa, ta), (pb, tb)| compare_targets(pa, ta, pb, tb, &sort_keys));

                let headers: Vec<&str> = vec![
                    "PROVIDER",
                    "MODEL",
                    "WEIGHT",
                    "PRICE",
                    "INTELLIGENCE",
                    "API KEY ENV",
                ];

                let table_rows: Vec<Vec<String>> = rows
                    .into_iter()
                    .map(|(p, t)| {
                        vec![
                            p.name.clone(),
                            registry::target_public_model(t).to_string(),
                            (if t.weight == 0 { 1 } else { t.weight }).to_string(),
                            format_optional_f64(t.price),
                            format_optional_f64(t.intelligence),
                            t.api_key_env.as_deref().unwrap_or("<inherit>").to_string(),
                        ]
                    })
                    .collect();
                print_table(&headers, table_rows);
            }
        }
        ModelCommand::Remove {
            provider,
            upstream_model,
            public_model,
            api_key_env,
        } => {
            let selector = TargetSelector {
                upstream_model: upstream_model.clone(),
                public_model,
                api_key_env,
            };
            let removed = registry::remove_target(&mut cfg, &provider, &selector)?;
            config::save(config_path, &cfg)?;
            println!(
                "model target removed: provider={} upstream_model={} public_model={}",
                provider,
                removed.upstream_model,
                registry::target_public_model(&removed)
            );
            println!("restart openagent-router to apply config changes");
        }
    }
    Ok(())
}

async fn log_requests(req: Request, next: Next) -> Response {
    let method = req.method().clone();
    let uri = req.uri().clone();
    let started = std::time::Instant::now();
    tracing::info!(method = %method, path = %uri, "incoming request");
    let resp = next.run(req).await;
    let status = resp.status().as_u16();
    let ms = started.elapsed().as_millis();
    tracing::info!(method = %method, path = %uri, status = status, duration_ms = ms, "request completed");
    resp
}

async fn healthz() -> &'static str {
    "ok"
}

/// OpenAI-compatible model list: public model names with at least one healthy target.
async fn list_models(State(st): State<AppState>) -> Json<serde_json::Value> {
    let targets = st.targets.read().await;
    let pools = st.pools.read().await;
    let now_ms = now_epoch_ms();

    let mut names: Vec<String> = targets
        .values()
        .filter(|t| is_target_eligible(t, now_ms))
        .map(|t| t.public_model.clone())
        .collect();

    for pool in pools.values() {
        let has_member = pool.member_target_ids.iter().any(|id| {
            targets
                .get(id)
                .map(|t| is_target_eligible(t, now_ms))
                .unwrap_or(false)
        });
        if has_member {
            names.push(pool.public_model.clone());
        }
    }

    names.sort();
    names.dedup();

    let data: Vec<serde_json::Value> = names
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "object": "model",
                "owned_by": "openagent-router"
            })
        })
        .collect();

    Json(json!({ "object": "list", "data": data }))
}

fn openai_error(status: StatusCode, code: &str, message: &str) -> Response {
    let body = json!({
        "error": {
            "message": message,
            "type": "router_error",
            "code": code,
            "param": null
        }
    });
    (status, Json(body)).into_response()
}

#[derive(Debug, Clone)]
struct SelectedTarget {
    target: Target,
    provider: crate::model::Provider,
    pool_public_model: String,
    affinity_key: Option<AffinityKey>,
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn is_target_eligible(t: &Target, now_ms: u64) -> bool {
    if !t.enabled {
        return false;
    }
    match t.runtime.status {
        TargetStatus::Disabled | TargetStatus::Dead | TargetStatus::Blacklisted => return false,
        TargetStatus::Healthy | TargetStatus::Recovering => {}
    }
    if let Some(until) = t.runtime.cooldown_until_epoch_ms {
        if now_ms < until {
            return false;
        }
    }
    true
}

fn extract_session_key(headers: &HeaderMap, payload: &Value, pool: &RuntimePool) -> Option<String> {
    let header_name = pool.affinity_header.trim();
    let header_name_lc = header_name.to_ascii_lowercase();
    let from_header = headers
        .iter()
        .find(|(k, _)| {
            let name = k.as_str().to_ascii_lowercase();
            name == header_name_lc || name == "x-session-id" || name == "x-conversation-id"
        })
        .and_then(|(_, v)| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let from_user = payload
        .get("user")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    from_header.or(from_user)
}

fn build_affinity_key(pool: &RuntimePool, session: Option<String>) -> Option<AffinityKey> {
    if !pool.sticky {
        return None;
    }
    let scope = pool.affinity_scope.trim().to_ascii_lowercase();
    let session_part = match scope.as_str() {
        "model" => "__model__".to_string(),
        _ => session?,
    };
    Some(AffinityKey {
        scope: if scope.is_empty() {
            "session_model".to_string()
        } else {
            scope
        },
        model: pool.public_model.clone(),
        session: session_part,
    })
}

fn direct_pool_for_model(
    requested_model: &str,
    targets: &std::collections::HashMap<String, Target>,
    global: &AppState,
) -> Option<RuntimePool> {
    let mut member_ids: Vec<String> = targets
        .values()
        .filter(|t| t.public_model == requested_model)
        .map(|t| t.id.clone())
        .collect();
    member_ids.sort();
    if member_ids.is_empty() {
        return None;
    }
    let lb = &global.config.lb;
    Some(RuntimePool {
        id: format!("direct:{requested_model}"),
        provider_id: String::new(),
        public_model: requested_model.to_string(),
        member_target_ids: member_ids,
        sticky: lb.sticky,
        strategy: if lb.algorithm.trim().is_empty() {
            "weighted_round_robin".to_string()
        } else {
            lb.algorithm.trim().to_string()
        },
        affinity_scope: if lb.affinity_scope.trim().is_empty() {
            "session_model".to_string()
        } else {
            lb.affinity_scope.trim().to_string()
        },
        affinity_header: if lb.affinity_header.trim().is_empty() {
            "X-Session-ID".to_string()
        } else {
            lb.affinity_header.trim().to_string()
        },
        affinity_ttl: Duration::from_millis(
            parse_duration_ms(&lb.affinity_ttl).unwrap_or(30 * 60 * 1000),
        ),
    })
}

fn resolve_pool(
    requested_model: &str,
    pools: &std::collections::HashMap<String, RuntimePool>,
    targets: &std::collections::HashMap<String, Target>,
    st: &AppState,
) -> Option<RuntimePool> {
    if let Some(pool) = pools.get(requested_model) {
        return Some(pool.clone());
    }
    direct_pool_for_model(requested_model, targets, st)
}

fn weighted_pick(candidates: &[Target], counter: usize) -> Option<Target> {
    if candidates.is_empty() {
        return None;
    }
    let total: usize = candidates.iter().map(|t| (t.weight.max(1)) as usize).sum();
    if total == 0 {
        return candidates.first().cloned();
    }
    let mut x = counter % total;
    for t in candidates {
        let w = (t.weight.max(1)) as usize;
        if x < w {
            return Some(t.clone());
        }
        x -= w;
    }
    candidates.last().cloned()
}

async fn select_target_for_request(
    st: &AppState,
    requested_model: &str,
    headers: &HeaderMap,
    payload: &Value,
    exclude: &HashSet<String>,
) -> Result<SelectedTarget, String> {
    let now_ms = now_epoch_ms();
    let targets = st.targets.read().await;
    let pools = st.pools.read().await;
    let providers = st.providers.read().await;

    let Some(pool) = resolve_pool(requested_model, &pools, &targets, st) else {
        return Err(format!(
            "no configured target or pool for model '{requested_model}'"
        ));
    };

    let session = extract_session_key(headers, payload, &pool);
    let affinity_key = build_affinity_key(&pool, session);

    let mut candidates: Vec<Target> = pool
        .member_target_ids
        .iter()
        .filter_map(|id| targets.get(id).cloned())
        .filter(|t| !exclude.contains(&t.id))
        .filter(|t| is_target_eligible(t, now_ms))
        .collect();

    if candidates.is_empty() {
        // As a fallback, if pool was direct-resolved by model name, also consider any matching targets.
        if pool.id.starts_with("direct:") {
            candidates = targets
                .values()
                .filter(|t| t.public_model == requested_model)
                .filter(|t| !exclude.contains(&t.id))
                .filter(|t| is_target_eligible(t, now_ms))
                .cloned()
                .collect();
        }
    }

    candidates.sort_by(|a, b| a.id.cmp(&b.id));
    if candidates.is_empty() {
        return Err(format!(
            "no healthy target configured for model '{requested_model}'"
        ));
    }

    let mut chosen: Option<Target> = None;
    if let Some(key) = &affinity_key {
        let mut rt = st.runtime.write().await;
        // expire stale entries lazily
        let ttl = pool.affinity_ttl;
        let now_inst = Instant::now();
        rt.affinity
            .retain(|_, v| now_inst.duration_since(v.last_used) <= ttl);
        if let Some(entry) = rt.affinity.get(key) {
            if let Some(t) = candidates.iter().find(|t| t.id == entry.target_id) {
                chosen = Some(t.clone());
            }
        }
        if chosen.is_none() {
            let counter = rt.rr_counters.entry(pool.public_model.clone()).or_insert(0);
            let picked =
                weighted_pick(&candidates, *counter).or_else(|| candidates.first().cloned());
            if let Some(p) = &picked {
                *counter = counter.saturating_add(1);
                rt.affinity.insert(
                    key.clone(),
                    AffinityEntry {
                        target_id: p.id.clone(),
                        last_used: Instant::now(),
                    },
                );
            }
            chosen = picked;
        } else if let Some(key) = &affinity_key {
            if let Some(entry) = rt.affinity.get_mut(key) {
                entry.last_used = Instant::now();
            }
        }
    } else {
        let mut rt = st.runtime.write().await;
        let counter = rt.rr_counters.entry(pool.public_model.clone()).or_insert(0);
        chosen = weighted_pick(&candidates, *counter).or_else(|| candidates.first().cloned());
        if chosen.is_some() {
            *counter = counter.saturating_add(1);
        }
    }

    let Some(target) = chosen else {
        return Err(format!(
            "no healthy target configured for model '{requested_model}'"
        ));
    };
    let Some(provider) = providers.get(&target.provider_id).cloned() else {
        return Err(format!(
            "provider '{}' not found for selected target",
            target.provider_id
        ));
    };

    Ok(SelectedTarget {
        target,
        provider,
        pool_public_model: pool.public_model,
        affinity_key,
    })
}

fn classify_upstream_failure(status: StatusCode) -> (bool, bool) {
    // (retryable, is_rate_limited)
    if status.as_u16() == 429 {
        return (true, true);
    }
    if status.is_server_error()
        || status.as_u16() == 408
        || status.as_u16() == 401
        || status.as_u16() == 403
    {
        return (true, false);
    }
    (false, false)
}

fn should_retry_status(status: StatusCode, retry_on: &[String]) -> bool {
    let s = status.as_u16();
    let has = |name: &str| retry_on.iter().any(|r| r == name);
    if s == 429 {
        return has("http_429") || has("rate_limited") || has("http_5xx") || retry_on.is_empty();
    }
    if s == 408 {
        return has("http_408") || has("timeout");
    }
    if s == 401 || s == 403 {
        return has("upstream_401_403");
    }
    if status.is_server_error() {
        return has("http_5xx");
    }
    false
}

async fn clear_affinity_for_target(st: &AppState, pool_public_model: &str, target_id: &str) {
    let mut rt = st.runtime.write().await;
    rt.affinity
        .retain(|k, v| !(k.model == pool_public_model && v.target_id == target_id));
}

async fn mark_target_success(st: &AppState, target_id: &str) {
    let mut targets = st.targets.write().await;
    if let Some(t) = targets.get_mut(target_id) {
        t.runtime.status = TargetStatus::Healthy;
        t.runtime.last_error = None;
        t.runtime.recovery_failures = 0;
        t.runtime.cooldown_until_epoch_ms = None;
        t.runtime.next_probe_epoch_ms = None;
    }
}

async fn mark_target_failure(
    st: &AppState,
    target_id: &str,
    error: String,
    status: Option<StatusCode>,
) {
    let now_ms = now_epoch_ms();
    let check_interval_ms =
        parse_duration_ms(&st.config.health.check_interval).unwrap_or(10 * 60 * 1000);
    let cooldown_429_ms = parse_duration_ms(&st.config.health.cooldown_429).unwrap_or(60_000);
    let recovery_threshold = st.config.health.recovery_failure_threshold;
    let is_429 = status.map(|s| s.as_u16() == 429).unwrap_or(false);

    let mut targets = st.targets.write().await;
    if let Some(t) = targets.get_mut(target_id) {
        t.runtime.last_error = Some(error);
        t.runtime.last_check_at = None;
        if is_429 {
            t.runtime.status = TargetStatus::Blacklisted;
            t.runtime.cooldown_until_epoch_ms = Some(now_ms.saturating_add(cooldown_429_ms));
            t.runtime.next_probe_epoch_ms = t.runtime.cooldown_until_epoch_ms;
            // 429 is temporary; do not count as recovery failure.
        } else {
            t.runtime.status = TargetStatus::Blacklisted;
            t.runtime.blacklist_count = t.runtime.blacklist_count.saturating_add(1);
            t.runtime.recovery_failures = t.runtime.recovery_failures.saturating_add(1);
            t.runtime.blacklisted_at = None;
            t.runtime.cooldown_until_epoch_ms = None;
            t.runtime.next_probe_epoch_ms = Some(now_ms.saturating_add(check_interval_ms));
            if recovery_threshold > 0 && t.runtime.recovery_failures >= recovery_threshold as u64 {
                if st
                    .config
                    .health
                    .delete_mode
                    .trim()
                    .eq_ignore_ascii_case("soft")
                {
                    t.runtime.status = TargetStatus::Disabled;
                    t.enabled = false;
                } else {
                    t.runtime.status = TargetStatus::Dead;
                    t.enabled = false;
                }
            }
        }
    }
}

async fn mark_target_transport_failure(st: &AppState, target_id: &str, error: String) {
    mark_target_failure(st, target_id, error, None).await;
}

async fn proxy_chat_completions(
    State(st): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut payload: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return openai_error(
                StatusCode::BAD_REQUEST,
                "invalid_json",
                &format!("invalid JSON body: {e}"),
            );
        }
    };

    let model = payload
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if model.is_empty() {
        return openai_error(
            StatusCode::BAD_REQUEST,
            "missing_model",
            "request body must include a non-empty `model`",
        );
    }

    let is_stream = payload
        .get("stream")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let max_attempts = (st.config.health.retry.max_attempts.max(1)) as usize;
    let mut tried: HashSet<String> = HashSet::new();
    let mut last_err: Option<Response> = None;

    for attempt in 0..max_attempts {
        let selected = match select_target_for_request(&st, &model, &headers, &payload, &tried)
            .await
        {
            Ok(s) => s,
            Err(msg) => {
                if tried.is_empty() {
                    tracing::warn!(model = %model, error = %msg, "no routable target for requested model");
                    return openai_error(StatusCode::NOT_FOUND, "model_not_found", &msg);
                }
                break;
            }
        };

        tried.insert(selected.target.id.clone());
        let target = selected.target.clone();
        let provider = selected.provider.clone();

        let secret = resolve_secret(&target.api_key, &target.api_key_env)
            .or_else(|| resolve_secret(&provider.api_key, &provider.api_key_env));

        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "model".to_string(),
                Value::String(target.upstream_model.clone()),
            );
        }

        let base = normalize_base_url(&provider.base_url);
        let url = format!("{base}/chat/completions");

        tracing::info!(
            requested_model = %model,
            upstream_model = %target.upstream_model,
            provider = %provider.name,
            target_id = %target.id,
            attempt = attempt + 1,
            max_attempts = max_attempts,
            stream = is_stream,
            upstream_url = %url,
            has_api_key = secret.is_some(),
            "proxying chat completion"
        );

        let mut req = st
            .http
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .json(&payload);

        if let Some(secret) = secret {
            req = req.bearer_auth(secret);
        } else {
            tracing::warn!(
                provider = %provider.name,
                target_id = %target.id,
                "no API key resolved for upstream request; sending without Authorization"
            );
        }

        if is_stream {
            req = req.header(header::ACCEPT, "text/event-stream");
        }

        let upstream = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                let err = format!("failed to contact upstream: {e}");
                tracing::error!(error = %e, url = %url, target_id = %target.id, "upstream request failed");
                mark_target_transport_failure(&st, &target.id, err.clone()).await;
                clear_affinity_for_target(&st, &selected.pool_public_model, &target.id).await;
                last_err = Some(openai_error(
                    StatusCode::BAD_GATEWAY,
                    "upstream_request_failed",
                    &err,
                ));
                continue;
            }
        };

        let status =
            StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
        let (retryable, is_429) = classify_upstream_failure(status);
        let retry_on = &st.config.health.retry.retry_on;
        let should_retry = (retry_on.is_empty() && retryable)
            || should_retry_status(status, retry_on)
            || (is_429 && retryable);

        if status.is_success() {
            mark_target_success(&st, &target.id).await;
            // refresh affinity timestamp
            if let Some(key) = selected.affinity_key.clone() {
                let mut rt = st.runtime.write().await;
                rt.affinity.insert(
                    key,
                    AffinityEntry {
                        target_id: target.id.clone(),
                        last_used: Instant::now(),
                    },
                );
            }

            let content_type = upstream
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/json")
                .to_string();

            tracing::info!(
                requested_model = %model,
                upstream_model = %target.upstream_model,
                provider = %provider.name,
                target_id = %target.id,
                upstream_status = status.as_u16(),
                upstream_content_type = %content_type,
                "upstream response"
            );

            let mut builder = Response::builder().status(status);
            builder = builder.header(header::CONTENT_TYPE, content_type);
            for name in [
                header::RETRY_AFTER,
                header::HeaderName::from_static("x-request-id"),
            ] {
                if let Some(value) = upstream.headers().get(&name) {
                    builder = builder.header(name, value.clone());
                }
            }
            let body = Body::from_stream(upstream.bytes_stream());
            return match builder.body(body) {
                Ok(resp) => resp,
                Err(e) => {
                    tracing::error!(error = %e, "failed to build proxy response");
                    openai_error(
                        StatusCode::BAD_GATEWAY,
                        "proxy_response_build_failed",
                        &format!("failed to build response: {e}"),
                    )
                }
            };
        }

        let err_body = upstream.text().await.unwrap_or_default();
        let err_msg = format!(
            "upstream status {} from provider '{}' target '{}': {}",
            status.as_u16(),
            provider.name,
            target.id,
            err_body.chars().take(500).collect::<String>()
        );

        if should_retry {
            mark_target_failure(&st, &target.id, err_msg.clone(), Some(status)).await;
            clear_affinity_for_target(&st, &selected.pool_public_model, &target.id).await;
            tracing::warn!(
                requested_model = %model,
                target_id = %target.id,
                status = status.as_u16(),
                attempt = attempt + 1,
                max_attempts = max_attempts,
                "retryable upstream failure; trying next target"
            );
            last_err = Some(openai_error(
                StatusCode::BAD_GATEWAY,
                "upstream_error",
                &err_msg,
            ));
            continue;
        }

        // Non-retryable upstream response (e.g. 400). Pass through.
        tracing::info!(
            requested_model = %model,
            target_id = %target.id,
            status = status.as_u16(),
            "upstream returned non-retryable error; forwarding"
        );
        let ct = "application/json";
        let mut builder = Response::builder().status(status);
        builder = builder.header(header::CONTENT_TYPE, ct);
        return match builder.body(Body::from(err_body)) {
            Ok(resp) => resp,
            Err(e) => openai_error(
                StatusCode::BAD_GATEWAY,
                "proxy_response_build_failed",
                &format!("failed to build response: {e}"),
            ),
        };
    }

    last_err.unwrap_or_else(|| {
        openai_error(
            StatusCode::BAD_GATEWAY,
            "upstream_request_failed",
            "all upstream attempts failed",
        )
    })
}

fn spawn_health_loop(st: AppState) {
    let interval_ms = parse_duration_ms(&st.config.health.check_interval).unwrap_or(10 * 60 * 1000);
    let tick_ms = interval_ms.clamp(5_000, 60_000);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(tick_ms));
        loop {
            tick.tick().await;
            if let Err(e) = run_health_checks_once(&st).await {
                tracing::warn!(error = %e, "health check loop iteration failed");
            }
        }
    });
}

async fn run_health_checks_once(st: &AppState) -> Result<()> {
    let now_ms = now_epoch_ms();
    let probe_path = if st.config.health.probe_path.trim().is_empty() {
        "/models".to_string()
    } else {
        st.config.health.probe_path.trim().to_string()
    };
    let timeout_ms = parse_duration_ms(&st.config.health.probe_timeout).unwrap_or(10_000);

    let candidates: Vec<(String, String, String, Option<String>)> = {
        let targets = st.targets.read().await;
        let providers = st.providers.read().await;
        let mut out = Vec::new();
        for t in targets.values() {
            let due = t
                .runtime
                .next_probe_epoch_ms
                .map(|x| now_ms >= x)
                .unwrap_or(false);
            let is_cooldown_expired = t
                .runtime
                .cooldown_until_epoch_ms
                .map(|x| now_ms >= x)
                .unwrap_or(false);
            let needs_probe = matches!(
                t.runtime.status,
                TargetStatus::Blacklisted | TargetStatus::Recovering
            ) || (t.runtime.cooldown_until_epoch_ms.is_some()
                && is_cooldown_expired);
            if !needs_probe || !due {
                // Also recover expired cooldowns without probe when they were 429-temp.
                continue;
            }
            let Some(p) = providers.get(&t.provider_id) else {
                continue;
            };
            let base = normalize_base_url(&p.base_url);
            let url = format!(
                "{base}{}",
                if probe_path.starts_with('/') {
                    probe_path.clone()
                } else {
                    format!("/{probe_path}")
                }
            );
            let secret = resolve_secret(&t.api_key, &t.api_key_env)
                .or_else(|| resolve_secret(&p.api_key, &p.api_key_env));
            out.push((t.id.clone(), t.public_model.clone(), url, secret));
        }
        out
    };

    for (target_id, model, url, secret) in candidates {
        let is_cooldown_only = {
            let targets = st.targets.read().await;
            targets
                .get(&target_id)
                .map(|t| {
                    t.runtime.blacklist_count == 0
                        && t.runtime.recovery_failures == 0
                        && t.runtime.cooldown_until_epoch_ms.is_some()
                })
                .unwrap_or(false)
        };

        if is_cooldown_only {
            // 429 cooldown expiry: add back without probe.
            mark_target_success(st, &target_id).await;
            tracing::info!(target_id = %target_id, model = %model, "cooldown expired; target added back");
            continue;
        }

        let client = reqwest::Client::builder()
            .timeout(Duration::from_millis(timeout_ms))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let mut req = client.get(&url);
        if let Some(secret) = secret {
            req = req.bearer_auth(secret);
        }
        let resp = req.send().await;
        match resp {
            Ok(r) if r.status().is_success() => {
                mark_target_success(st, &target_id).await;
                tracing::info!(target_id = %target_id, model = %model, status = r.status().as_u16(), "health probe succeeded; target recovered");
            }
            Ok(r) => {
                let status =
                    StatusCode::from_u16(r.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
                let msg = format!("health probe returned status {}", status.as_u16());
                mark_target_failure(st, &target_id, msg, Some(status)).await;
                tracing::warn!(target_id = %target_id, model = %model, status = status.as_u16(), "health probe failed");
            }
            Err(e) => {
                let msg = format!("health probe error: {e}");
                mark_target_transport_failure(st, &target_id, msg).await;
                tracing::warn!(target_id = %target_id, model = %model, error = %e, "health probe request error");
            }
        }
    }

    // Opportunistically clear expired cooldowns that were not scheduled (defensive).
    let mut targets = st.targets.write().await;
    for t in targets.values_mut() {
        if let Some(until) = t.runtime.cooldown_until_epoch_ms {
            if now_ms >= until
                && matches!(t.runtime.status, TargetStatus::Blacklisted)
                && t.runtime.blacklist_count == 0
                && t.runtime.recovery_failures == 0
            {
                t.runtime.status = TargetStatus::Healthy;
                t.runtime.cooldown_until_epoch_ms = None;
                t.runtime.next_probe_epoch_ms = None;
                t.runtime.last_error = None;
            }
        }
    }

    Ok(())
}
