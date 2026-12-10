use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;

use crate::config::{normalize_base_url, resolve_secret, Config, ProviderConfig, TargetConfig};

#[derive(Debug, Clone, Default)]
pub struct TargetSelector {
    pub upstream_model: String,
    pub public_model: Option<String>,
    pub api_key_env: Option<String>,
}

pub fn slug(s: &str) -> String {
    let mapped: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();

    mapped
        .split('-')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

pub fn provider_id(name: &str) -> String {
    slug(name)
}

pub fn find_provider<'a>(cfg: &'a Config, name: &str) -> Option<&'a ProviderConfig> {
    let id = provider_id(name);
    cfg.providers.iter().find(|p| provider_id(&p.name) == id)
}

pub fn find_provider_mut<'a>(cfg: &'a mut Config, name: &str) -> Option<&'a mut ProviderConfig> {
    let id = provider_id(name);
    cfg.providers
        .iter_mut()
        .find(|p| provider_id(&p.name) == id)
}

pub fn add_provider(cfg: &mut Config, mut provider: ProviderConfig) -> Result<()> {
    provider.name = provider.name.trim().to_string();
    if provider.name.is_empty() {
        bail!("provider name cannot be empty");
    }
    provider.base_url = normalize_base_url(&provider.base_url);
    if provider.base_url.is_empty() {
        bail!("provider base_url cannot be empty");
    }
    if provider.kind.trim().is_empty() {
        provider.kind = "openai_compatible".to_string();
    }
    let id = provider_id(&provider.name);
    if id.is_empty() {
        bail!("provider name produces an empty id");
    }
    if cfg.providers.iter().any(|p| provider_id(&p.name) == id) {
        bail!("provider already exists: {}", provider.name);
    }
    for t in &mut provider.targets {
        normalize_target(t)?;
    }
    cfg.providers.push(provider);
    Ok(())
}

pub fn remove_provider(cfg: &mut Config, name: &str) -> Result<(ProviderConfig, usize)> {
    let id = provider_id(name);
    let idx = cfg
        .providers
        .iter()
        .position(|p| provider_id(&p.name) == id)
        .ok_or_else(|| anyhow!("provider not found: {name}"))?;
    let removed = cfg.providers.remove(idx);
    let removed_targets = removed.targets.len();
    Ok((removed, removed_targets))
}

fn normalize_target(target: &mut TargetConfig) -> Result<()> {
    target.upstream_model = target.upstream_model.trim().to_string();
    if target.upstream_model.is_empty() {
        bail!("upstream_model cannot be empty");
    }
    if let Some(pm) = &target.public_model {
        let trimmed = pm.trim().to_string();
        if trimmed.is_empty() {
            target.public_model = None;
        } else {
            target.public_model = Some(trimmed);
        }
    }
    if target.weight == 0 {
        target.weight = 1;
    }
    if let Some(env) = &target.api_key_env {
        let trimmed = env.trim().to_string();
        target.api_key_env = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
    }
    if let Some(key) = &target.api_key {
        if key.is_empty() {
            target.api_key = None;
        }
    }
    Ok(())
}

pub fn target_public_model(target: &TargetConfig) -> &str {
    target
        .public_model
        .as_deref()
        .unwrap_or(&target.upstream_model)
}

pub fn add_target(cfg: &mut Config, provider_name: &str, mut target: TargetConfig) -> Result<()> {
    normalize_target(&mut target)?;
    let provider = find_provider_mut(cfg, provider_name)
        .ok_or_else(|| anyhow!("provider not found: {provider_name}"))?;

    let duplicate = provider.targets.iter().any(|t| {
        t.upstream_model == target.upstream_model
            && target_public_model(t) == target_public_model(&target)
            && t.api_key_env == target.api_key_env
            && t.api_key == target.api_key
    });
    if duplicate {
        bail!(
            "target already exists for provider '{}' (upstream_model='{}', public_model='{}')",
            provider.name,
            target.upstream_model,
            target_public_model(&target)
        );
    }

    provider.targets.push(target);
    Ok(())
}

pub fn remove_target(
    cfg: &mut Config,
    provider_name: &str,
    selector: &TargetSelector,
) -> Result<TargetConfig> {
    let provider = find_provider_mut(cfg, provider_name)
        .ok_or_else(|| anyhow!("provider not found: {provider_name}"))?;

    let mut matches: Vec<usize> = provider
        .targets
        .iter()
        .enumerate()
        .filter(|(_, t)| {
            if t.upstream_model != selector.upstream_model {
                return false;
            }
            if let Some(pm) = &selector.public_model {
                if target_public_model(t) != pm {
                    return false;
                }
            }
            if let Some(env) = &selector.api_key_env {
                if t.api_key_env.as_deref() != Some(env.as_str()) {
                    return false;
                }
            }
            true
        })
        .map(|(i, _)| i)
        .collect();

    if matches.is_empty() {
        bail!(
            "target not found for provider '{}' (upstream_model='{}')",
            provider.name,
            selector.upstream_model
        );
    }
    if matches.len() > 1 {
        bail!(
            "multiple targets match provider '{}' upstream_model='{}'; specify --public-model and/or --api-key-env",
            provider.name,
            selector.upstream_model
        );
    }

    let idx = matches.remove(0);
    Ok(provider.targets.remove(idx))
}

pub fn list_targets<'a>(
    cfg: &'a Config,
    provider_name: Option<&str>,
) -> Vec<(&'a ProviderConfig, &'a TargetConfig)> {
    let mut out = Vec::new();
    for p in &cfg.providers {
        if let Some(name) = provider_name {
            if provider_id(&p.name) != provider_id(name) {
                continue;
            }
        }
        for t in &p.targets {
            out.push((p, t));
        }
    }
    out
}

#[derive(Debug, Deserialize)]
struct ModelsResponse {
    #[serde(default)]
    data: Vec<ModelItem>,
}

#[derive(Debug, Deserialize)]
struct ModelItem {
    id: String,
}

pub async fn discover_models(
    provider: &ProviderConfig,
    http: &reqwest::Client,
) -> Result<Vec<String>> {
    let base = normalize_base_url(&provider.base_url);
    if base.is_empty() {
        bail!("provider '{}' has empty base_url", provider.name);
    }
    let url = format!("{base}/models");
    let mut req = http.get(&url);
    if let Some(secret) = resolve_secret(&provider.api_key, &provider.api_key_env) {
        req = req.bearer_auth(secret);
    } else if let Some(env) = &provider.api_key_env {
        bail!(
            "provider '{}' has no usable API key; set env var {} or configure api_key/api_key_env",
            provider.name,
            env
        );
    }

    let resp = req
        .send()
        .await
        .with_context(|| format!("failed to call provider model discovery: {url}"))?;
    let status = resp.status();
    let body = resp
        .text()
        .await
        .context("failed to read discovery response body")?;
    if !status.is_success() {
        bail!(
            "provider model discovery failed ({}): {}",
            status,
            body.chars().take(300).collect::<String>()
        );
    }

    let parsed: ModelsResponse = serde_json::from_str(&body).with_context(|| {
        format!(
            "failed to parse discovery response as OpenAI models list: {}",
            &body.chars().take(300).collect::<String>()
        )
    })?;
    let mut ids: Vec<String> = parsed
        .data
        .into_iter()
        .map(|m| m.id.trim().to_string())
        .filter(|id| !id.is_empty())
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

pub fn merge_discovered_targets(provider: &mut ProviderConfig, model_ids: &[String]) -> usize {
    let mut added = 0usize;
    for id in model_ids {
        let exists = provider
            .targets
            .iter()
            .any(|t| t.upstream_model == *id && target_public_model(t) == id.as_str());
        if exists {
            continue;
        }
        provider.targets.push(TargetConfig {
            upstream_model: id.clone(),
            public_model: Some(id.clone()),
            api_key_env: None,
            api_key: None,
            weight: 1,
            price: None,
            intelligence: None,
        });
        added += 1;
    }
    added
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_cfg() -> Config {
        Config::default()
    }

    #[test]
    fn slug_normalizes() {
        assert_eq!(slug("Command Code"), "command-code");
        assert_eq!(slug("  My__Provider!! "), "my-provider");
        assert_eq!(provider_id("CommandCode"), "commandcode");
    }

    #[test]
    fn add_and_remove_provider() {
        let mut cfg = base_cfg();
        add_provider(
            &mut cfg,
            ProviderConfig {
                name: "CommandCode".into(),
                kind: "openai_compatible".into(),
                base_url: "https://api.commandcode.ai/provider/v1/".into(),
                api_key_env: Some("CMD_API_KEY".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(cfg.providers.len(), 1);
        assert_eq!(
            cfg.providers[0].base_url,
            "https://api.commandcode.ai/provider/v1"
        );

        let err = add_provider(
            &mut cfg,
            ProviderConfig {
                name: "commandcode".into(),
                base_url: "https://example.com/v1".into(),
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("already exists"));

        let (_, removed_targets) = remove_provider(&mut cfg, "CommandCode").unwrap();
        assert_eq!(removed_targets, 0);
        assert!(cfg.providers.is_empty());
    }

    #[test]
    fn add_remove_target_and_ambiguity() {
        let mut cfg = base_cfg();
        add_provider(
            &mut cfg,
            ProviderConfig {
                name: "p1".into(),
                base_url: "https://example.com/v1".into(),
                ..Default::default()
            },
        )
        .unwrap();

        add_target(
            &mut cfg,
            "p1",
            TargetConfig {
                upstream_model: "m1".into(),
                public_model: Some("alias".into()),
                api_key_env: Some("K1".into()),
                weight: 1,
                ..Default::default()
            },
        )
        .unwrap();
        add_target(
            &mut cfg,
            "p1",
            TargetConfig {
                upstream_model: "m1".into(),
                public_model: Some("alias".into()),
                api_key_env: Some("K2".into()),
                weight: 1,
                ..Default::default()
            },
        )
        .unwrap();

        let err = remove_target(
            &mut cfg,
            "p1",
            &TargetSelector {
                upstream_model: "m1".into(),
                public_model: Some("alias".into()),
                api_key_env: None,
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("multiple targets match"));

        let removed = remove_target(
            &mut cfg,
            "p1",
            &TargetSelector {
                upstream_model: "m1".into(),
                public_model: Some("alias".into()),
                api_key_env: Some("K1".into()),
            },
        )
        .unwrap();
        assert_eq!(removed.api_key_env.as_deref(), Some("K1"));
        assert_eq!(cfg.providers[0].targets.len(), 1);
    }

    #[test]
    fn merge_discovered_targets_skips_existing() {
        let mut p = ProviderConfig {
            name: "p".into(),
            base_url: "https://example.com/v1".into(),
            targets: vec![TargetConfig {
                upstream_model: "m1".into(),
                public_model: Some("m1".into()),
                weight: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let added = merge_discovered_targets(&mut p, &["m1".into(), "m2".into(), "m2".into()]);
        assert_eq!(added, 1);
        assert_eq!(p.targets.len(), 2);
        assert!(p.targets.iter().any(|t| t.upstream_model == "m2"));
    }
}
