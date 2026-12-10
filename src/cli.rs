use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "openagent-router")]
#[command(about = "OpenAI-compatible LLM gateway for agent tools; manage providers/models via CLI")]
pub struct Cli {
    /// Path to YAML config file.
    #[arg(long, global = true, default_value = "config.yaml")]
    pub config: String,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the agent-facing HTTP server (default).
    Serve,
    /// Manage upstream providers.
    Provider {
        #[command(subcommand)]
        action: ProviderCommand,
    },
    /// Manage model routes/targets for a provider.
    #[command(alias = "target")]
    Model {
        #[command(subcommand)]
        action: ModelCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProviderCommand {
    /// Register a new provider.
    Add {
        /// Provider name (used as stable id/slug).
        #[arg(long)]
        name: String,
        /// Provider base URL, e.g. https://api.example.com/v1
        #[arg(long)]
        base_url: String,
        /// Provider type (default: openai_compatible).
        #[arg(long = "type", default_value = "openai_compatible")]
        kind: String,
        /// Environment variable containing the provider API key (recommended).
        #[arg(long)]
        api_key_env: Option<String>,
        /// Inline API key (discouraged; prefer --api-key-env).
        #[arg(long)]
        api_key: Option<String>,
        /// Discover models from the provider's /models endpoint after adding.
        #[arg(long, default_value_t = false)]
        discover_models: bool,
    },
    /// List configured providers.
    List,
    /// Show one provider and its configured targets.
    Show {
        /// Provider name.
        #[arg(long)]
        name: String,
    },
    /// Remove a provider and its targets from config.
    Remove {
        /// Provider name.
        #[arg(long)]
        name: String,
    },
    /// Discover models from a configured provider and add missing targets.
    Discover {
        /// Provider name.
        #[arg(long)]
        name: String,
        /// Filter discovered models before adding (repeatable). Format: key=value (substring match, case-insensitive).
        /// Examples: --filter name=:free  --filter model=claude
        /// Keys: name/model (matches model id), public-model, upstream-model, provider, api-key-env.
        /// Shorthand: `--filter :free` behaves like `name=:free`.
        #[arg(long = "filter", value_name = "KEY=VALUE")]
        filters: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ModelCommand {
    /// Add a model target route under a provider.
    Add {
        /// Provider name.
        #[arg(long)]
        provider: String,
        /// Upstream model id sent to the provider.
        #[arg(long)]
        upstream_model: String,
        /// Public model id exposed by the router (defaults to upstream model).
        #[arg(long)]
        public_model: Option<String>,
        /// Environment variable containing the API key for this target.
        #[arg(long)]
        api_key_env: Option<String>,
        /// Inline API key for this target (discouraged; prefer --api-key-env).
        #[arg(long)]
        api_key: Option<String>,
        /// Relative weight for load balancing.
        #[arg(long, default_value_t = 1)]
        weight: u32,
        /// Optional price metadata (e.g. USD per 1M tokens) for sorting/display.
        #[arg(long)]
        price: Option<f64>,
        /// Optional intelligence/quality score for sorting/display.
        #[arg(long)]
        intelligence: Option<f64>,
    },
    /// List configured model targets.
    List {
        /// Filter by provider name.
        #[arg(long)]
        provider: Option<String>,
        /// Filter targets (repeatable). Format: key=value (substring match, case-insensitive).
        /// Examples: --filter name=:free  --filter provider=commandcode  --filter model=claude
        /// Keys: name/model (matches public or upstream model name), public-model, upstream-model, provider, api-key-env.
        #[arg(long = "filter", value_name = "KEY=VALUE")]
        filters: Vec<String>,
        /// Sort keys (comma-separated). Supported: provider, public-model, upstream-model, weight, api-key-env, price, intelligence.
        /// Append :asc or :desc (default: asc). Example: --sort price:asc,intelligence:desc
        #[arg(long, default_value = "provider,public-model,upstream-model")]
        sort: String,
    },
    /// Remove a model target route from a provider.
    Remove {
        /// Provider name.
        #[arg(long)]
        provider: String,
        /// Upstream model id to remove.
        #[arg(long)]
        upstream_model: String,
        /// Public model id to disambiguate.
        #[arg(long)]
        public_model: Option<String>,
        /// API key env to disambiguate.
        #[arg(long)]
        api_key_env: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn parse_default_serve() {
        let cli = Cli::try_parse_from(["openagent-router"]).unwrap();
        assert!(matches!(cli.command, None));
        assert_eq!(cli.config, "config.yaml");
    }

    #[test]
    fn parse_provider_add() {
        let cli = Cli::try_parse_from([
            "openagent-router",
            "--config",
            "cfg.yaml",
            "provider",
            "add",
            "--name",
            "commandcode",
            "--base-url",
            "https://api.commandcode.ai/provider/v1",
            "--api-key-env",
            "CMD_API_KEY",
            "--discover-models",
        ])
        .unwrap();
        match cli.command.unwrap() {
            Command::Provider {
                action:
                    ProviderCommand::Add {
                        name,
                        base_url,
                        kind,
                        api_key_env,
                        api_key,
                        discover_models,
                    },
            } => {
                assert_eq!(name, "commandcode");
                assert_eq!(base_url, "https://api.commandcode.ai/provider/v1");
                assert_eq!(kind, "openai_compatible");
                assert_eq!(api_key_env.as_deref(), Some("CMD_API_KEY"));
                assert!(api_key.is_none());
                assert!(discover_models);
            }
            _ => panic!("unexpected command"),
        }
    }

    #[test]
    fn parse_model_add_and_target_alias() {
        let cli = Cli::try_parse_from([
            "openagent-router",
            "model",
            "add",
            "--provider",
            "commandcode",
            "--upstream-model",
            "m1",
            "--public-model",
            "p1",
            "--weight",
            "2",
        ])
        .unwrap();
        match cli.command.unwrap() {
            Command::Model {
                action:
                    ModelCommand::Add {
                        provider,
                        upstream_model,
                        public_model,
                        weight,
                        ..
                    },
            } => {
                assert_eq!(provider, "commandcode");
                assert_eq!(upstream_model, "m1");
                assert_eq!(public_model.as_deref(), Some("p1"));
                assert_eq!(weight, 2);
            }
            _ => panic!("unexpected command"),
        }

        let cli2 = Cli::try_parse_from([
            "openagent-router",
            "target",
            "list",
            "--provider",
            "commandcode",
        ])
        .unwrap();
        match cli2.command.unwrap() {
            Command::Model {
                action:
                    ModelCommand::List {
                        provider,
                        sort,
                        filters,
                    },
            } => {
                assert_eq!(provider.as_deref(), Some("commandcode"));
                assert_eq!(sort, "provider,public-model,upstream-model");
                assert!(filters.is_empty());
            }
            _ => panic!("unexpected command"),
        }
    }

    #[test]
    fn parse_model_remove() {
        let cli = Cli::try_parse_from([
            "openagent-router",
            "model",
            "remove",
            "--provider",
            "commandcode",
            "--upstream-model",
            "m1",
            "--public-model",
            "p1",
        ])
        .unwrap();
        match cli.command.unwrap() {
            Command::Model {
                action:
                    ModelCommand::Remove {
                        provider,
                        upstream_model,
                        public_model,
                        ..
                    },
            } => {
                assert_eq!(provider, "commandcode");
                assert_eq!(upstream_model, "m1");
                assert_eq!(public_model.as_deref(), Some("p1"));
            }
            _ => panic!("unexpected command"),
        }
    }
}
