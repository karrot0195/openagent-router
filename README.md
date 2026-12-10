# openagent-router

`openagent-router` is a small OpenAI-compatible LLM gateway for agent tools. It sits between your agents and upstream model providers, exposes a single OpenAI-style API, and routes each request to a configured upstream target.

## What it does

- Exposes OpenAI-compatible endpoints:
  - `GET /healthz`
  - `GET /v1/models`
  - `POST /v1/chat/completions` (streaming and non-streaming passthrough)
- Routes by the requested `model` name to configured provider targets.
- Supports load-balancing across multiple targets for the same public model (weighted round-robin by default).
- Supports session affinity (sticky routing) via `X-Session-ID` / `X-Conversation-ID` (or payload `user`).
- Retries/fails over to another healthy target on retryable upstream failures.
- Tracks target health in-memory: marks failing targets blacklisted/cooldown, probes them on an interval, and restores them when healthy.
- Supports virtual pool models (one public model name backed by multiple member targets), e.g. `openagent-free:free`.
- Managed by YAML config + CLI (config changes are applied on restart).

## Quick start

### 1) Build

Requires Rust (stable).

```bash
cargo build
```

### 2) Create a config

```bash
cp config.example.yaml config.yaml
```

Edit `config.yaml` and set your provider(s), model targets, and (optionally) a pool.

Set the provider API key in your environment (the config references it by env var name):

```bash
export CMD_API_KEY="your-provider-api-key"
```

### 3) Run the router

```bash
cargo run -- serve --config config.yaml
# or
make run
```

Default listen address is `http://0.0.0.0:9040` (configured by `server.host` / `server.port`).

## Configuration

`config.yaml` is the runtime source of truth. See `config.example.yaml` for a full example.

Minimal example:

```yaml
server:
  host: 0.0.0.0
  port: 9040

lb:
  algorithm: weighted_round_robin
  sticky: true
  affinity_scope: session_model
  affinity_header: X-Session-ID
  affinity_ttl: 30m

health:
  check_interval: 10m
  probe_timeout: 10s
  probe_path: /models
  recovery_failure_threshold: 5
  cooldown_429: 60s
  retry:
    max_attempts: 3
    retry_on: [connect_error, timeout, http_5xx, upstream_401_403, http_408]

providers:
  - name: commandcode
    type: openai_compatible
    base_url: https://api.commandcode.ai/provider/v1
    api_key_env: CMD_API_KEY
    targets:
      - upstream_model: some/model:free
        public_model: some/model:free
        weight: 1

    pools:
      - public_model: openagent-free:free
        members:
          source: targets
          upstream_model_suffix: ":free"
```

Notes:
- `public_model` is the name clients request from the router. `upstream_model` is the name sent to the provider.
- `pools` create a virtual public model that load-balances across matching member targets.
- Secrets should be referenced via `api_key_env` (avoid inline keys).

## CLI

The CLI manages `config.yaml`. Restart the server after config changes.

```bash
# Add a provider
openagent-router provider add --config config.yaml \
  --name commandcode \
  --base-url https://api.commandcode.ai/provider/v1 \
  --api-key-env CMD_API_KEY

# Discover upstream models and add missing targets
openagent-router provider discover --config config.yaml --name commandcode

# List providers / models
openagent-router provider list --config config.yaml
openagent-router model list --config config.yaml

# Add a model target explicitly
openagent-router model add --config config.yaml \
  --provider commandcode \
  --upstream-model deepseek/deepseek-v4-flash \
  --public-model deepseek/deepseek-v4-flash

# Remove a model target
openagent-router model remove --config config.yaml \
  --provider commandcode \
  --upstream-model deepseek/deepseek-v4-flash
```

During development you can run the same commands via Cargo:

```bash
cargo run -- provider list --config config.yaml
```

## API usage

### Health check

```bash
curl http://localhost:9040/healthz
```

### List models

```bash
curl http://localhost:9040/v1/models
```

`/v1/models` returns public models that currently have at least one eligible target (healthy/enabled, not in cooldown). This includes pool public models (for example `openagent-free:free`) when their members are eligible, and also individual target public models.

### Chat completions

```bash
curl http://localhost:9040/v1/chat/completions \
  -H "Content-Type: application/json" \
  -H "X-Session-ID: demo-session-1" \
  -d '{
    "model": "openagent-free:free",
    "messages": [
      {"role": "user", "content": "Hello!"}
    ]
  }'
```

Use the same request shape you would send to an OpenAI-compatible `/v1/chat/completions` endpoint. The router selects an eligible upstream target for the requested model, injects the upstream provider API key, and forwards the request.

For streaming, pass `"stream": true` (SSE is proxied through).

## How routing works (current behavior)

- The router resolves the requested `model` to a pool (explicit pool name) or to matching direct targets.
- It picks an eligible target (healthy/enabled, not cooling down). With sticky routing enabled, it prefers the previously selected target for the same affinity key.
- On retryable upstream failures (connect/timeout/5xx/408/401/403/429 as configured), it marks the target unhealthy/cooldown and retries another target (bounded by `health.retry.max_attempts`).
- A background health loop probes blacklisted/cooldown-expired targets (`GET {base_url}{probe_path}` by default) and restores them on success.
- Runtime health state is in-memory (it resets on process restart).

## Development

```bash
cargo fmt
cargo check
cargo test
```

## Current limitations

- No admin HTTP API (management is CLI + config file).
- No persistent runtime health/metrics store yet (SQLite config field exists, but runtime state is in-memory).
- `server.caller_keys` is defined in config but caller auth is not enforced by the current server.
- Model discovery is a CLI action (`provider discover`), not automatic on server startup.

See `PROJECT_PLAN.md` for the broader design and roadmap.
