# openagent-router

> Status: Draft v2 — expanded from the original notes. See §13 for open decisions where the spec needs confirmation.

## 1. Purpose & goals

Expose one REST API that agent tools can call exactly like the OpenAI API. The router runs between agents and partner model providers (Command Code, etc.) and:

- Maintain a registry of partner providers, API keys, and the models they serve.
- Load-balance requests for the same logical model across multiple healthy provider targets.
- Keep session affinity ("stickiness") per model/session so traffic does not hop between providers unnecessarily (better prompt-cache hits, stable conversations).
- Passively detect upstream errors; eject a failing target into a blacklist and remove it from the load-balancer pool.
- Actively re-check blacklisted targets every 10 minutes; return them to the pool automatically when healthy.
- Permanently remove a target that exceeds the recovery limit (default 5 failed checks). Thresholds are configurable.
- Persist the registry and expose an admin/management API plus observability.

The router is a drop-in replacement for the OpenAI base URL: agents only change `base_url` and API key. It serves OpenAI-compatible `GET /v1/models` and `POST /v1/chat/completions` (streaming and non-streaming).

Non-goals for MVP: multi-node high availability / leader election, billing/metering, model hosting or fine-tuning. These can be added later.

## 2. Domain model

```
Agent / Tool
   |  OpenAI-compatible API (/v1/models, /v1/chat/completions)
   v
+------------------------------+
|        openagent-router     |
| auth - routing - LB - sticky |
| health checker - management   |
+---------------+--------------+
                | proxy with upstream Bearer key
      +---------+----------+
      v         v          v
   Target A  Target B   Target C     (provider + key + upstream model)
   healthy   blacklist  healthy
```

- **Provider** — a partner API endpoint. Fields: `id`, `name`, `type` (`openai_compatible`, with `commandcode` as a preset), `base_url`, auth (`api_key` or `api_key_env`), optional extra headers, timestamps. A provider serves many models.
- **Target / Backend** — the unit of load balancing and health: one routable upstream model = (`provider`, optional key override, `upstream_model`, `public_model`, `weight`). Several targets can share one `public_model` to form a pool (different keys and/or providers). Runtime state (not part of registration): `status`, `blacklist_count`, `recovery_failures`, `blacklisted_at`, `last_check_at`, `next_check_at`, `last_error`.
- **Route / public model** — the model name agents send; maps to a pool of enabled targets.
- **Affinity key** — identifies a sticky session; always scoped together with the model name.

A target is uniquely identified by (`provider_id`, `upstream_model`, and an optional key label). One Command Code account contributes many model targets; multiple keys for the same account, or multiple providers, become separate targets in the same pool.

## 3. Functional requirements

- **FR-1 Registration & discovery.** Register providers/targets declaratively (config file) and/or at runtime (admin API). `POST /admin/providers` with `discover_models: true` calls the provider's `GET /models` and creates a target per returned model. Targets can also be added explicitly, including per-target API keys for key pools.
- **FR-2 Unified caller API.** OpenAI-compatible `GET /v1/models` and `POST /v1/chat/completions` (stream + non-stream). Optional pass-through for `/v1/completions` and `/v1/embeddings`. Caller auth is optional; upstream keys are never returned to clients.
- **FR-3 Load balancing.** For each public model, distribute requests across its healthy targets using weighted round-robin (default), with `least_connections`, `random`, and consistent-hash/sticky modes. Only `HEALTHY` targets receive traffic.
- **FR-4 Stickiness / session affinity.** Once a session is routed to a target for a model, keep routing that `(session, model)` pair to the same healthy target. The affinity key comes from a caller header (`X-Session-ID` / `X-Conversation-ID`), else the payload `user`, else a hash of the model + recent messages. Mappings have an idle TTL. If the pinned target is blacklisted, fail over to another healthy target and re-pin. Two scopes are supported: `session_model` (default; balances across sessions, sticky within a session+model) and `model` (one active target per model for all traffic with failover — active/passive, maximum stickiness).
- **FR-5 Passive health checks & error classification.** Classify upstream responses: connection/timeout/5xx and upstream `401/403` eject the target; caller `4xx` and model-not-found do not; `429` opens a short rate-limit cooldown rather than counting toward permanent deletion. On ejectable errors, retry another healthy target within a bounded attempt budget.
- **FR-6 Active checks, recovery, deletion.** A background loop probes blacklisted targets every 10 minutes (per-target schedule). A successful probe returns the target to the pool and resets its failure counter. Failed probes increment a counter; after 5 consecutive failed recovery probes the target is removed (hard delete by default; soft-disable + audit tombstone is configurable). An optional flap rule also removes a target that is blacklisted/recovered more than 5 times overall. See §6 and §13 — the exact meaning of "exceeded 5 times" needs confirmation.
- **FR-7 Persistence & management.** Registrations persist in SQLite; a YAML file can seed them. Runtime health/counters are in-memory by default. The admin API lists targets with state and supports add/remove/enable/disable/manual-recover.
- **FR-8 Observability.** Structured logs, Prometheus metrics (`/metrics`), router health (`/healthz`), and per-target state via the admin API.

## 4. API reference

### 4.1 Caller-facing API (agents use this)

OpenAI-compatible. If `server.caller_keys` is set, requests must send `Authorization: Bearer <router-key>`; the router then injects the correct upstream provider key itself.

- `GET /v1/models` — list public model names that have at least one enabled target.
- `POST /v1/chat/completions` — route, load-balance, and proxy a chat completion. Supports `"stream": true` (SSE) and non-streaming. Optional pass-through: `POST /v1/completions`, `POST /v1/embeddings`.

Example — register the Command Code provider and auto-discover its models:

```bash
curl -X POST http://localhost:9040/admin/providers \
  -H 'Content-Type: application/json' \
  -d '{
    "name": "commandcode",
    "type": "openai_compatible",
    "base_url": "https://api.commandcode.ai/provider/v1",
    "api_key_env": "CMD_API_KEY",
    "discover_models": true
  }'
# discovery calls: GET https://api.commandcode.ai/provider/v1/models
# with header: Authorization: Bearer $CMD_API_KEY
```

Example — explicitly add one model target (or an extra key for the same provider). `api_key` overrides the provider key for this target, enabling key pools:

```bash
curl -X POST http://localhost:9040/admin/targets \
  -H 'Content-Type: application/json' \
  -d '{
    "provider_id": "commandcode",
    "upstream_model": "deepseek/deepseek-v4-flash",
    "public_model": "deepseek/deepseek-v4-flash",
    "weight": 1,
    "api_key_env": "CMD_API_KEY_2"
  }'
```

Example — an agent calls the router exactly like the OpenAI API (the original Command Code call, but pointed at the router and with a session header for stickiness):

```bash
curl http://localhost:9040/v1/chat/completions \
  -H "Authorization: Bearer $ROUTER_KEY" \
  -H "Content-Type: application/json" \
  -H "X-Session-ID: conv-123" \
  -d '{
    "model": "deepseek/deepseek-v4-flash",
    "messages": [{"role": "user", "content": "Hello!"}],
    "stream": true
  }'
# router forwards to a healthy target, e.g.:
#   POST https://api.commandcode.ai/provider/v1/chat/completions
#   Authorization: Bearer $CMD_API_KEY
```

### 4.2 Admin / management API

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/admin/providers` | Register a provider; optionally discover + create targets. |
| `GET` | `/admin/providers` | List providers (keys redacted). |
| `GET` | `/admin/providers/{id}` | Provider detail. |
| `DELETE` | `/admin/providers/{id}` | Remove provider and its targets. |
| `POST` | `/admin/targets` | Add an explicit target / key-pool entry. |
| `GET` | `/admin/targets` | List targets with runtime health; filter by `model` or `status`. |
| `GET` | `/admin/targets/{id}` | One target with counters and `last_error`. |
| `PATCH` | `/admin/targets/{id}` | Update weight, public alias, or enabled flag. |
| `DELETE` | `/admin/targets/{id}` | Remove a target. |
| `POST` | `/admin/targets/{id}/blacklist` | Manually eject. |
| `POST` | `/admin/targets/{id}/recover` | Probe now and add back if healthy. |
| `GET` | `/healthz` | Router liveness. |
| `GET` | `/metrics` | Prometheus metrics. |

`GET /admin/targets` response item example:

```json
{
  "id": "tgt_01H...",
  "provider_id": "commandcode",
  "upstream_model": "deepseek/deepseek-v4-flash",
  "public_model": "deepseek/deepseek-v4-flash",
  "weight": 1,
  "enabled": true,
  "status": "blacklisted",
  "blacklist_count": 2,
  "recovery_failures": 3,
  "blacklisted_at": "2026-12-10T09:40:00+07:00",
  "last_check_at": "2026-12-10T10:10:00+07:00",
  "next_check_at": "2026-12-10T10:20:00+07:00",
  "last_error": "502 Bad Gateway from upstream"
}
```

## 5. Routing, load balancing, and stickiness

For each request:

1. Resolve the pool: all enabled, `HEALTHY` targets whose `public_model` equals the requested `model`. If the pool is empty, return `503` (no healthy upstream for that model).
2. Derive the affinity key, in priority order:
   - `X-Session-ID` / `X-Conversation-ID` request header,
   - else the payload `user` field,
   - else `hash(model + first/last message content)`.
3. If stickiness is enabled and an affinity mapping exists for `(model, key)` to a target that is still `HEALTHY`, use it.
4. Otherwise pick a target from the healthy pool:
   - **Sticky/consistent-hash mode (default):** rendezvous or consistent hashing on `(model, key)` over healthy target IDs. The same key maps to the same target while the pool is stable; adding/removing a target remaps only the affected keys.
   - **Weighted round-robin / least-connections / random:** used when there is no affinity key or when `lb.algorithm` selects them.
5. Store/update the affinity mapping `(model, key) -> target_id` with an idle TTL (default 30m). Mappings are lazily cleaned on expiry and when a target is ejected.
6. Forward the request, injecting the target's upstream key. On an ejectable error before the response starts, record the failure, blacklist/eject the target per §6, pick the next healthy target, update the affinity mapping, and retry — bounded by `health.retry.max_attempts` (default 3) or the number of healthy targets, whichever is smaller.

Notes:

- **Failover breaks stickiness only for the ejected session:** if the pinned target is unhealthy, the session is re-pinned to the failover target. This is intentional; a dead target must not hold sessions.
- **Streaming:** transparent retry is only safe before response headers / the first SSE byte are sent. Once streaming has started, a mid-stream failure is propagated to the client; the target is still counted as a failure/ejected.
- **Non-idempotency:** chat completions are not idempotent. Retrying after a connect failure or an upstream `5xx` returned before any generation is normally safe, but a timeout after generation may have produced tokens upstream (possible double cost). Keep retries bounded and, where supported, honor an idempotency header. Do not retry caller `4xx` errors.

## 6. Health, blacklist, and recovery

### 6.1 States

```
                         ejectable error: network/timeout/5xx/upstream 401/403
   HEALTHY  ------------------------------------------------------------------> BLACKLISTED
      ^                                                                          |
      |  probe OK (or POST /admin/targets/{id}/recover)                          | active probe
      |  reset recovery_failures                                                 | every 10 min
      +--------------------------------------------------------------------------+
      |                                                                          |
      |                                              probe FAIL: recovery_failures += 1
      |                                                - if < 5: stay BLACKLISTED, next_check = now + 10m
      |                                                - if >= 5: -> DEAD (delete / disable, stop probing)
      |
      +-- (optional flap rule) blacklist_count >= flap_threshold within window -> DEAD
```

- **HEALTHY** — in the load-balancer pool, receiving traffic.
- **BLACKLISTED** (circuit open) — removed from the pool; not sent traffic; scheduled for active probe.
- **DEAD** — recovery limit exceeded; removed from the registry/pool (default hard delete) or soft-disabled; no longer probed. A tombstone/audit record and log line are kept.

### 6.2 Active probe

- Default probe for OpenAI-compatible providers: `GET {base_url}/models` with the provider's Bearer key and a short timeout (10s). `2xx` means healthy. This costs no tokens. For Command Code: `GET https://api.commandcode.ai/provider/v1/models` with `Authorization: Bearer $CMD_API_KEY`.
- Fallback for providers without `GET /models`: a minimal `POST /chat/completions` with `max_tokens: 1` (configurable).
- Scheduling is per target: a dispatcher ticks every ~15–30s and runs probes that are due. Each blacklisted target is probed 10 minutes after it was blacklisted / its last failed check, then every 10 minutes while it remains blacklisted.
- Probe success: status -> HEALTHY, target re-added to the pool, `recovery_failures` reset to 0; `blacklist_count` (lifetime flaps) is retained unless it has been stable for a reset window.
- Probe failure: `recovery_failures += 1`; reschedule; at threshold -> DEAD.

### 6.3 The "exceeded 5 times, then delete" rule — two readings

The original note is ambiguous; the plan supports both, with #1 as the default.

1. **Failed recovery probes (default).** While blacklisted, the target is checked every 10 minutes. If it fails **5 consecutive recovery checks** (~50 minutes unhealthy, never once returning healthy), it is deleted. Any successful probe adds it back and resets the counter. This matches "auto-check every 10 minutes and add back if healthy; exceeded 5 [failed checks], then delete."
2. **Repeated blacklist / flap cycles.** Every `HEALTHY -> BLACKLISTED` transition increments `blacklist_count`. If a target is ejected and later recovers **more than 5 times** (flapping), it is deleted as unreliable. This matches "add back if healthy again; [if it exceeds] 5 times, delete." Enable with `health.flap_blacklist_threshold: 5` (default `0` = off).

`health.recovery_failure_threshold` (default `5`) and `health.flap_blacklist_threshold` (default `0`) are independently configurable. Deletion mode is configurable: `delete_mode: hard` (default, honors "delete"; keeps an audit tombstone) or `delete_mode: soft` (set `enabled=false`, status `DEAD`, stop probing; recoverable via admin API). **Please confirm the intended counting and delete semantics — see §13.**

### 6.4 Error classification

| Upstream condition | Eject / blacklist? | Retry another target? | Counts toward deletion? |
|---|---|---|---|
| Connect/DNS/TLS error, connect/read timeout, HTTP 408 | Yes | Yes | Yes (failure) |
| HTTP 500 / 502 / 503 / 504 | Yes | Yes | Yes |
| Upstream HTTP 401 / 403 (bad key/auth) | Yes (target credential is bad) | Try other targets | Yes; recovery probe confirms |
| HTTP 429 rate limited | Temporary cooldown (honor `Retry-After`), not hard blacklist | Yes, if another target is available | No permanent count by default |
| HTTP 400 / 404 / 422 and other caller 4xx | No — client error, pass through | No | No |
| Caller auth failure at the router (`/v1`) | Router returns 401; not an upstream event | — | No |

If every healthy target is exhausted (all blacklisted or rate-limited), the router returns `503` (no healthy upstream) or `429` with `Retry-After` when rate-limited, rather than queueing indefinitely.

## 7. Configuration

Declarative YAML seeds the registry; the admin API can add/modify at runtime (persisted in SQLite). Secrets should be supplied via `*_env` references, not written inline.

```yaml
server:
  host: 0.0.0.0
  port: 9040
  # caller_keys:                 # if set, /v1/* requires Authorization: Bearer <key>
  #   - env: ROUTER_KEY_1

lb:
  algorithm: weighted_round_robin   # weighted_round_robin | least_connections | random | consistent_hash
  sticky: true
  affinity_scope: session_model     # session_model (default) | model (active/passive per model)
  affinity_header: X-Session-ID     # also accepts X-Conversation-ID
  affinity_ttl: 30m

health:
  check_interval: 10m               # active probe interval for blacklisted targets
  probe_timeout: 10s
  probe_path: /models               # GET {base_url}{probe_path}; fallback to chat if unsupported
  recovery_failure_threshold: 5     # consecutive failed probes -> delete/disable
  flap_blacklist_threshold: 0       # 0 = off; set 5 to also delete after 5 blacklist episodes
  delete_mode: hard                # hard (remove + tombstone) | soft (enabled=false)
  cooldown_429: 60s                 # temporary circuit-open on rate limit
  retry:
    max_attempts: 3
    retry_on: [connect_error, timeout, http_5xx, upstream_401_403, http_408]

persistence:
  database: sqlite:///./data/router.db

providers:
  - name: commandcode
    type: openai_compatible
    base_url: https://api.commandcode.ai/provider/v1
    api_key_env: CMD_API_KEY
    discover_models: true
    # extra_headers: {}
    # targets:                       # explicit / extra keys beyond discovery
    #   - upstream_model: deepseek/deepseek-v4-flash
    #     public_model: deepseek/deepseek-v4-flash
    #     api_key_env: CMD_API_KEY_2
    #     weight: 1
```

## 8. Tech stack and project layout

**Language: Rust** (decided — see §13.7). Async, memory-safe, single static binary; well suited to a high-throughput LLM proxy/gateway. Toolchain: stable Rust (verified on 1.100).

Core crates:

- **tokio** — async runtime (`rt-multi-thread`, `macros`, `net`, `time`, `sync`).
- **axum** + **tower** / **tower-http** — HTTP server, routing, extractors, middleware (tracing, timeout, compression).
- **reqwest** (`rustls-tls`, `json`, `stream`) — async upstream client; SSE streaming via `bytes_stream()` and axum `Body::from_stream`.
- **serde** + **serde_json** — config and API (de)serialization.
- **serde_yaml** + **dotenvy** — YAML config file and env/`.env` secret references (`api_key_env`).
- **sqlx** (`sqlite`, `runtime-tokio-rustls`) — registry persistence with runtime queries and migrations (no compile-time DB needed). The runnable scaffold starts with the in-memory registry + YAML seed; SQLite wiring follows in M1.
- **tracing** + **tracing-subscriber** — structured logs.
- **metrics** + **metrics-exporter-prometheus** — `/metrics`.
- **thiserror** / **anyhow** — error types and axum `IntoResponse`.
- **chrono** (`serde`), **uuid** (`v4`, `serde`), **tokio::sync::RwLock** — timestamps, IDs, concurrent registry/sticky state.
- Tests: `cargo test` with **wiremock**/`mockito` for upstream mocking and `reqwest` as the test client.

Project layout:

```
openagent-router/
├── PROJECT_PLAN.md
├── README.md
├── config.example.yaml
├── Cargo.toml
├── migrations/
│   └── 0001_init.sql
├── src/
│   ├── main.rs          # entrypoint: config, tracing, state, axum server, background tasks
│   ├── config.rs        # Config structs + YAML/env loading
│   ├── error.rs         # RouterError -> axum IntoResponse
│   ├── model.rs         # Provider, Target, TargetStatus, API request/response types
│   ├── state.rs         # AppState: http client, registry, sticky map, config
│   ├── registry.rs      # provider/target CRUD + GET /models discovery + persistence
│   ├── balancer.rs      # LB algorithms, consistent hash, sticky affinity map
│   ├── proxy.rs         # /v1/chat/completions forwarding, streaming, retries, classify
│   ├── health.rs        # probe loop + blacklist/recover/delete state machine
│   ├── admin.rs         # /admin/* handlers
│   ├── public_api.rs    # /v1/models, /v1/chat/completions handlers
│   └── observability.rs # tracing setup, /metrics, /healthz
└── tests/
    ├── balancer.rs
    ├── sticky.rs
    ├── health.rs
    ├── proxy.rs
    └── admin_api.rs
```

Build & run:

```bash
cargo build
cargo run -- --config config.yaml
cargo test
```

> Implementation follows the milestones in §12. The initial scaffold is a runnable, in-memory server (`/healthz`, `/v1/models`, `/admin/providers`, `/admin/targets` with GET + POST); model discovery, chat proxying, load balancing/stickiness, and the health/blacklist loop are added in M1–M4, with SQLite persistence.

## 9. End-to-end request flow

1. Agent sends `POST /v1/chat/completions` with `model`, `messages`, optional `stream`, and ideally `X-Session-ID`.
2. Router authenticates the caller (if `caller_keys` is set), resolves the public model, and gets its healthy target pool.
3. Derive the affinity key; if a healthy sticky target exists for `(model, key)`, use it; otherwise pick via the configured LB algorithm and store the mapping with a TTL.
4. Proxy the request to the target, injecting that target's upstream Bearer key; return the JSON or SSE stream to the agent.
5. On an ejectable error before the first response byte: classify it, record the failure, blacklist/eject the target per §6, retry the next healthy target, and re-pin the session. Caller `4xx` errors are passed through without retry.
6. The background health loop probes blacklisted targets every 10 minutes: recover to the pool on success, increment failure count on failure, and delete/disable at the threshold.
7. All transitions and requests emit structured logs and metrics; current state is visible via `GET /admin/targets`.

## 10. Edge cases and reliability

- **No healthy targets:** if all targets for a model are blacklisted or rate-limited, return `503` (no healthy upstream) or `429` with `Retry-After`; do not queue indefinitely.
- **Streaming failures:** once response headers / the first SSE byte are sent, the request cannot be transparently retried. Propagate the error to the client but still count the failure and eject the target.
- **Non-idempotent retries:** a timeout after upstream generation may have produced tokens (possible double cost). Retry only on connection establishment failures or early `5xx`, keep attempts bounded, and honor an idempotency header if the client/upstream supports one.
- **Sticky target removed:** fail over to another healthy target and re-pin; consistent hashing limits how many sessions remap when the pool changes.
- **Affinity map growth:** idle entries expire via TTL and are lazily cleaned; cap the map size if needed.
- **Unknown model / empty pool:** `404`/`400` from the router; `GET /v1/models` lists only aliases that have at least one enabled target.
- **Restart behavior:** providers/targets load from SQLite/YAML. Runtime health starts `HEALTHY` by default and passive checks re-eject bad upstreams quickly; persisting blacklist/counters is optional.
- **Timeouts and pools:** configure connect/read timeouts and httpx connection-pool limits; the active probe uses its own short timeout.
- **Single checker:** MVP runs one background health loop. Multi-instance HA would require leader election or distributed locking (future work).

## 11. Security

- Upstream API keys are supplied via environment/secret references (`api_key_env`), never written inline in YAML, never logged, and never returned by the admin API (redact on `GET /admin/providers` and `/admin/targets`).
- Caller-facing auth uses router API keys. The admin API (`/admin/*`) is privileged: bind it to an internal interface/network or require a separate admin key.
- Upstream keys are injected only into outbound proxy requests; error responses to agents must not include upstream credentials or internal details.
- Use TLS to the router (or behind a TLS-terminating proxy). Validate provider `base_url` scheme/host; only admins may set upstream URLs (prevents SSRF from callers).
- Keep an audit log of provider/target registration, deletion, and manual recover actions; on hard delete, retain a tombstone with the secret scrubbed.

## 12. Milestones

1. **M1 — Registry & admin:** config + SQLite, provider/target CRUD, Command Code `GET /models` discovery, `/admin/*` API.
2. **M2 — OpenAI-compatible proxy:** `GET /v1/models`, `POST /v1/chat/completions` (non-stream + SSE), caller auth, upstream key injection.
3. **M3 — Load balancing & stickiness:** healthy pools, weighted round-robin / consistent hash, affinity map with TTL, failover retries, error classification.
4. **M4 — Health & recovery:** passive eject/blacklist, 10-minute active probe, auto-recovery, threshold delete/disable, `429` cooldown, manual recover endpoint.
5. **M5 — Hardening:** metrics/logging/`/healthz`, tests with mocked upstreams, README, `config.yaml`, Docker packaging.

## 13. Open questions / decisions to confirm

Defaults are proposed; please confirm or adjust.

1. **"Exceeded 5 times, then delete" — what is counted?**
   - (a) **5 consecutive failed recovery probes** while blacklisted (~50 min unhealthy) → delete. *(default)*
   - (b) **5 blacklist/recover cycles** (flapping) → delete.
   - (c) Something else (e.g., 5 total health checks, or 5 errors before blacklist).
   The plan supports (a) via `recovery_failure_threshold` and (b) via `flap_blacklist_threshold`.
2. **Delete semantics:** hard delete from the registry (default, with an audit tombstone and secret scrubbed) vs soft disable (`enabled=false`, recoverable). Should the stored API key be removed on deletion?
3. **Stickiness key and scope:** require agents to send `X-Session-ID` (recommended), or fall back to payload `user` / message hash? Default scope is `session_model` (balance across sessions, sticky within a session+model); do you also want the literal "one sticky upstream per model" active/passive mode (`affinity_scope: model`)? Affinity TTL?
4. **Rate limits:** should upstream `429` cause blacklist/deletion, or only a short `Retry-After`-aware cooldown? *(default: cooldown only, no permanent count)*
5. **Load-balancing unit:** is the main use case multiple API keys for the *same* provider/account (key pool), multiple distinct providers serving the same model, or both? (Affects target/key modeling — both are supported.)
6. **Persistence:** SQLite + YAML seed acceptable, or config-file-only for MVP?
7. **Tech stack:** ✅ **Decided: Rust** — axum + tokio + reqwest + sqlx (see §8). Go/Node considered; Rust chosen for performance and single-binary deployment.
8. **Auth & exposure:** should `/v1/*` require router API keys from day one, and should `/admin/*` be on a separate protected port/listener?
9. **Health probe:** is unauthenticated-for-the-client `GET /provider/v1/models` a safe and sufficient liveness probe for Command Code, or is a tiny `max_tokens=1` chat probe more reliable?
10. **HA:** single-node MVP sufficient, or do you need multiple router instances now (requires shared state/locking)?
