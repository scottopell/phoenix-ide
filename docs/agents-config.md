# Named workers and execution tiers

Phoenix reads `$XDG_CONFIG_HOME/phoenix-ide/config.toml`, or
`$HOME/.config/phoenix-ide/config.toml` when `XDG_CONFIG_HOME` is unset.
Workers and tiers are loaded when a parent runtime is created. External models
are loaded when the Phoenix process starts. MCP is loaded at startup and
whenever you select **Reload MCP servers**.

```toml
version = 1

[agents.reviewer]
description = "Review a bounded change for correctness."
instructions = "Find concrete defects. Explain the trigger and consequence."
execution = [
  { model = "gpt-6.2-sol", connection = "codex", reasoning_effort = "high" },
]

[tiers.fast]
execution = [
  { model = "gpt-6-luna", connection = "codex", reasoning_effort = "low" },
]

[tiers.capable]
execution = [
  { model = "gpt-6.2-sol", connection = "codex", reasoning_effort = "high" },
]
```

Use model identifiers from your installation's catalog. A `connection` names an
access plan: one of your `[access.<name>]` plans (see Access plans below), or
when `[access]` is absent one of the built-in legacy plans `codex`, `anthropic`,
`openai_responses`, `openai_chat_completions`, or `mock`. Worker and tier entries
select plans without storing static API keys.

## MCP servers (`[mcp_servers]`)

Add server tables to the version 1 Phoenix user config. Use the same entry
fields as a legacy JSON `mcpServers` object. HTTP entries use `type = "http"`
and `url`. Stdio entries use `command` with optional `args` and `env`.
Use the same spellings for `timeoutSeconds`, `oauth.clientId`,
`oauth.callbackPort`, `oauth.callbackUrl`, and `oauth.scopes`.
HTTP entries can also define `headers` and static `auth`.

```toml
version = 1

[mcp_servers.workspace]
type = "http"
url = "https://mcp.example.com/mcp"
oauth = { callbackUrl = "http://127.0.0.1:49173/callback", scopes = "read" }

[mcp_servers.local-tools]
command = "/usr/local/bin/local-tools"
args = ["--stdio"]
env = { LOG_LEVEL = "warn" }
```

Phoenix reads native definitions first, followed by `~/.claude.json`,
`~/.cursor/mcp.json`, `.mcp.json` in the Phoenix process working directory,
and `~/.config/mcp/mcp.json`. The first usable definition for each
server name takes precedence. Keep the same name and settings when moving an
entry between files to preserve its connection and saved authorization.
An invalid native configuration causes MCP reload to report an error and
retain the current configuration. The bundled `--validate-user-config`
command validates the MCP tables without connecting to the servers.

## Access plans (`[access]` and `[routing]`)

An access plan is one authenticated, billable way to reach models: which account
pays, how Phoenix authenticates, which URL each protocol uses, and which models it
serves. The model catalog (built-ins plus `[[models]]`) only says what a model is;
plans say how to reach it; `[routing]` says which plan wins when several serve
the same model.

Home — Codex OAuth, an OpenAI key for quota overflow, a Google key for Gemini, an
Anthropic key:

```toml
version = 1

[access.codex]
auth = { kind = "codex_oauth" }

[access.openai]
auth = { kind = "env", var = "OPENAI_API_KEY" }
endpoints = { openai_responses = "https://api.openai.com/v1/responses" }
models_url = "https://api.openai.com/v1/models"

[access.google]
auth = { kind = "env", var = "GOOGLE_API_KEY", header = "bearer" }
endpoints = { openai_chat_completions = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions" }
models_url = "https://generativelanguage.googleapis.com/v1beta/openai/models"
names = { strip_prefix = "google/" }
include = ["google/*"]

[access.anthropic]
auth = { kind = "env", var = "ANTHROPIC_API_KEY" }
endpoints = { anthropic = "https://api.anthropic.com/v1/messages" }

[routing]
default = ["codex", "anthropic", "google", "openai"]
```

Work — Codex OAuth plus a generic multi-vendor gateway using a token helper:

```toml
[access.gateway]
auth = { kind = "helper", command = "my-auth-helper token", ttl_ms = 7200000, header = "bearer" }
models_url = "https://gateway.example.test/v1/models"
headers = { "X-Org" = "eng" }
request_tags = { team = "ide" }

[access.gateway.endpoints]
anthropic = "https://gateway.example.test/anthropic/v1/messages"
openai_responses = "https://gateway.example.test/openai/v1/responses"
openai_chat_completions = "https://gateway.example.test/v1/chat/completions"

[access.gateway.names]
add_prefix = { anthropic = "anthropic/", openai_responses = "openai/" }
overrides = { "claude-haiku-5-5" = "claude-haiku-5-5" }

[access.gateway.max_output_caps]
"claude-opus-5-5" = 64000

[routing]
default = ["codex", "gateway"]
families = { Google = ["gateway"] }
models = { "gpt-6-luna" = ["gateway", "codex"] }
default_model = "gpt-6.2-sol"
```

### Plan fields

Plan names match `^[a-z][a-z0-9_-]{0,63}$`; `mock` is reserved. Unknown fields
are rejected, and no field can hold a secret.

| Field | Meaning |
| --- | --- |
| `auth` (required) | `{ kind = "codex_oauth" }`: Phoenix's Codex login; at most one plan; built-in OpenAI Responses models only; no `endpoints`, `models_url`, `names` or `request_tags`. `{ kind = "env", var, header? }`: key read from that environment variable at startup; if it is unset the plan is unavailable and its status names the variable. `{ kind = "helper", command, ttl_ms?, header? }`: credential helper, same contract as `api_key_helper`, `ttl_ms` defaults to 7200000; plans with the same command and TTL share one helper run. Each run is stopped after 15 minutes. If the provider rejects the helper's token, Phoenix reruns the helper once and retries the request; if the new token is rejected too, the turn stops with an auth error. |
| `header` (in `auth`) | `"api_key"` (default) sends `x-api-key` to Anthropic and `Authorization: Bearer` to OpenAI protocols; `"bearer"` sends `Authorization: Bearer` everywhere. |
| `endpoints` | Exact URLs keyed by `anthropic`, `openai_responses`, `openai_chat_completions`, used as-is. Required (at least one) for `env` and `helper` plans; there are no implied provider URLs. A plan serves a model only if it has an endpoint for that model's protocol. An official provider URL behaves exactly like direct provider access. |
| `models_url` | Optional model-listing URL (see Model listing). |
| `headers`, `request_tags` | Sent only on this plan's requests and listing calls. Keys must not be blank; `authorization` / `x-api-key` headers are rejected; `request_tags` are rejected when the plan has an official provider endpoint. |
| `names` | Request-name translation: `strip_prefix`, `add_prefix` (a string, or a table keyed by protocol) and `overrides` (model ID → exact request name). An override wins; otherwise the catalog name has the prefix stripped, then added unless already present. `codex_oauth` always sends the catalog name. |
| `include`, `exclude` | Model-ID patterns, `*` matches any run of characters. Default `include` is every model whose protocol has an endpoint on the plan; `exclude` applies after. An exact entry naming an unknown model is an error. |
| `max_output_caps` | Model ID → positive cap, at most the catalog maximum. The route's output limit is the smaller of the two. |
| `connectivity_probe` | Optional check Phoenix runs after a network error or helper failure on this plan, to tell "the network is down" apart from other failures (see Connectivity probe). Allowed on every auth kind. |

### Connectivity probe

A plan reached through a VPN or other private network fails with a vague
connection or sign-in error when that network is down. A `connectivity_probe`
tells Phoenix how to check whether the plan is reachable:

```toml
[access.gateway.connectivity_probe]
kind = "http"
url = "https://gateway.internal.example.com/health"
timeout_ms = 3000
message = "VPN appears disconnected. Connect the VPN, then retry."

# or:  kind = "tcp",     address = "gateway.internal.example.com:443"
# or:  kind = "command", command = "vpn-cli status --connected"
```

The inline form works too:
`connectivity_probe = { kind = "command", command = "vpn-cli status --connected" }`.

| Field | Meaning |
| --- | --- |
| `kind` (required) | `"http"`: a plain `GET` to `url`; any HTTP response means reachable. `"tcp"`: connect to `address` (every resolved address is tried at once). `"command"`: run `command` with `sh -c`; exit 0 means reachable. |
| `url` (`http`) | `http` or `https` URL with a host; `user:password@` is rejected. Redirects are not followed and the body is not read. |
| `expect_status` (`http`, optional) | Non-empty list of status codes (100–599) that count as reachable, e.g. `[200, 204]`. |
| `address` (`tcp`) | `host:port` or `[ipv6]:port`. |
| `command` (`command`) | Shell command; stdin is closed and its output is discarded. |
| `timeout_ms` (optional) | 100–10000, default 3000. A check that times out counts as unreachable; a timed-out command is killed. |
| `message` (optional) | Up to 500 characters, shown when the plan is unreachable. Default: `Access plan '<name>' can't be reached. Check your network or VPN connection, then retry.` |

The probe never sends the plan's credential, `headers` or `request_tags`, and
logs and messages show only `scheme://host[:port]`, `host:port` or the word
`command`. Phoenix runs it only after a request on the plan fails with a network
error, after the plan's helper fails, or when you click "Check connection &
retry"; never at startup or before a request. Checks of the same probe share
one run, and checks triggered by failures reuse a result for 5 seconds.

When the probe reports the plan unreachable, the turn stops with "Can't reach
access plan" and your message instead of retrying. The banner checks again
every 5 seconds for up to 10 minutes and continues the conversation once the
plan is reachable (right away if the window has focus, otherwise when you
return to it); you can also retry, dismiss or switch plans. A sign-in panel
whose helper failed for the same reason shows the message and does not rerun
the helper.

Troubleshooting: if a plan keeps showing "Can't reach access plan" while the
network is up, run the probe by hand (`curl -sS -o /dev/null <url>`, `nc -z host
port`, or the command followed by `echo $?`). A probe that is wrong only adds a
misleading message; removing it restores the plain network error and its
automatic retries.

### Routing

`[routing].default` orders plans; declared plans it omits come after, by name.
`families` (catalog family → plans) and `models` (model ID → plans) override it,
with `models` > `families` > `default`; plans missing from an override list keep
their `default` order after it. A model's default plan is the first plan in its
order that currently offers it. `default_model` sets the product default model;
`DEFAULT_MODEL` in the environment still overrides it.

Every conversation is pinned to one plan, chosen at creation (the default plan
unless you pick another). When a model has more than one plan, the model picker
shows a `via <plan>` selector beside effort; you can switch plans between turns
the same way you switch models. Phoenix never fails over to another plan on its
own: quota, rate-limit and auth errors stay on the pinned plan. If a pinned plan
is removed or loses its credential, the next turn fails and names the plans that
serve the model.

### Model listing

A plan with `models_url` is listed in the background; startup never waits. Phoenix
lists right away; while a plan is still pending (for example, its helper has no
cached token yet) it checks every 5 seconds; after a failure it retries every 60
seconds; a good listing is refreshed after 15 minutes. Each fetch times out after
10 seconds. It only uses a helper
token that is already cached and never starts an interactive sign-in.

The listing decides which of the plan's models are offered in the picker,
`/api/models`, the spawn schema and new selections. It never blocks a
conversation already pinned to the plan. Matching accepts the model ID, the
translated request name, `<protocol>/<name>` forms, and IDs with a leading
`models/` (as Google's OpenAI-compatible listing returns). If a listing matches
none of the plan's models for a protocol, Phoenix ignores it for that protocol
and logs a warning. After one successful listing, a later failure keeps the last
good result. The Codex catalog stays advisory and never filters.

### Gemini Helium

Select `google/gemini-helium` in the picker or use that same model ID with a
`connection` in a named worker or exact `spawn_agents` selection. Helium as
parent can run one Work child at a time; a qualified parent may still select
Helium as a child.

For Google's [Gemini Developer API](https://aistudio.google.com/docs/openai#thinking),
use an API key with Helium access, available as `GOOGLE_API_KEY` to the Phoenix
process. Use the `google` plan above or this Helium-only config:

```toml
version = 1

[access.google]
auth = { kind = "env", var = "GOOGLE_API_KEY", header = "bearer" }
endpoints = { openai_chat_completions = "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions" }
models_url = "https://generativelanguage.googleapis.com/v1beta/openai/models"
include = ["google/gemini-helium"]
```

No name override is needed there: Phoenix sends `gemini-helium`. Buffered and
streaming requests both use top-level `reasoning_effort` for `minimal`, `low`,
`medium`, `high`, or `xhigh`; neither requests thought summaries.

For a gateway, first use its model listing with the credentials and headers
that Phoenix will use. On [Datadog AI Gateway](https://docs.datadoghq.com/ai_gateway/requests/),
that's `GET /ai/v1/models?category=language`. No Datadog Helium alias or
availability is confirmed. If Helium is listed, check the gateway's Model
Catalog and translation contract for Chat Completions support, then verify the
wire behavior below. Use the listed ID verbatim in place of the placeholder;
if it is a routing rule, confirm it does not fall back to another model.
For Datadog US1, use the endpoints below with your existing bearer credential
(scope `ai_gateway_usage`), or retain the `auth` helper and headers of your
existing plan. Use the base URL for your site if different:

```toml
[access.helium_gateway]
auth = { kind = "env", var = "DATADOG_ACCESS_TOKEN", header = "bearer" }
endpoints = { openai_chat_completions = "https://ai-gateway.datadoghq.com/ai/v1/chat/completions" }
models_url = "https://ai-gateway.datadoghq.com/ai/v1/models?category=language"
include = ["google/gemini-helium"]

[access.helium_gateway.names]
overrides = { "google/gemini-helium" = "<exact Helium ID from your gateway listing>" }
```

In legacy config (no `[access]`), set `OPENAI_CHAT_COMPLETIONS_BASE_URL` to the
exact Chat endpoint and use `OPENAI_API_KEY` or the credential helper. For a
gateway, set the exact name in `[llm.request_models.openai_chat_completions]` or:

```env
PHOENIX_LLM_REQUEST_MODELS={"openai_chat_completions":{"google/gemini-helium":"<exact Helium ID from your gateway listing>"}}
```

A wildcard include or name prefix is not a Helium opt-in. If your config has
an explicit routing order, include `helium_gateway` for `google/gemini-helium`
under `routing.models` or in `routing.default`. The usual
[listing rules](#model-listing) still apply.

The gateway must honor `low`, `medium`, and `high` as top-level
`reasoning_effort` for buffered requests and as `LOW`, `MEDIUM`, and `HIGH` in
`extra_body.google.thinking_config.thinking_level` for streaming. In streaming
mode Phoenix sets `include_thoughts: true` instead of sending `reasoning_effort`;
the gateway must mark summaries with `extra_content.google.thought = true` so
Phoenix counts them as progress, not answer text. It must also preserve signed
tool calls and images in tool-role results. Native-only routes, translations
that drop those fields, and the separate Vertex AI (Google Cloud) OpenAI-compatible
endpoint are outside this profile.

Both profiles use native `HIGH` when no effort is set (no explicit level on the
wire). Helium does not expose Fast, hosted tool search, or Google's native
long-decode continuation.

### macOS Keychain

There is no `keychain` auth kind. Keys that `Phoenix.app` stores in Keychain
arrive as environment variables, so use `env` (`ANTHROPIC_API_KEY`,
`OPENAI_API_KEY`). For any other Keychain item, use a helper:

```toml
[access.mygateway]
auth = { kind = "helper", command = "security find-generic-password -s my-item -w", header = "bearer" }
endpoints = { anthropic = "https://gateway.example.test/anthropic/v1/messages" }
```

### Moving from `[llm]` to `[access]`

Without `[access]`, Phoenix builds plans named `codex`, `anthropic`,
`openai_responses`, `openai_chat_completions` and `mock` from `[llm]` and the
environment, producing exactly the same requests as before. With `[access]`,
Phoenix refuses to start if the file also has `[llm]` or if any of these
environment variables is set: `LLM_API_KEY_HELPER`, `LLM_API_KEY_HELPER_TTL_MS`,
`LLM_AUTH_HEADER`, `LLM_CUSTOM_HEADERS`, `LLM_REQUEST_TAGS`, `ANTHROPIC_BASE_URL`,
`OPENAI_BASE_URL`, `OPENAI_RESPONSES_BASE_URL`, `OPENAI_CHAT_COMPLETIONS_BASE_URL`,
`PHOENIX_LLM_REQUEST_MODELS`. `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `[[models]]`,
`PHOENIX_LLM_MODELS`, `DEFAULT_MODEL` and `PHOENIX_ENABLE_MOCK_MODEL` stay valid.

| Legacy `[llm]` field / env var | Access-plan replacement |
| --- | --- |
| `api_key_helper` / `LLM_API_KEY_HELPER` | `auth = { kind = "helper", command = … }` |
| `api_key_helper_ttl_ms` / `LLM_API_KEY_HELPER_TTL_MS` | `auth.ttl_ms` |
| `auth_header` / `LLM_AUTH_HEADER` | `auth.header` |
| `ANTHROPIC_API_KEY`, `OPENAI_API_KEY` | `auth = { kind = "env", var = "…" }` |
| Codex login (`codex-auth.json`) | `auth = { kind = "codex_oauth" }` |
| `anthropic_base_url` / `ANTHROPIC_BASE_URL` | `endpoints.anthropic` |
| `openai_base_url` / `OPENAI_BASE_URL`, `openai_responses_base_url` / `OPENAI_RESPONSES_BASE_URL` | `endpoints.openai_responses` |
| `openai_chat_completions_base_url` / `OPENAI_CHAT_COMPLETIONS_BASE_URL` | `endpoints.openai_chat_completions` |
| Model listing derived from base URLs | `models_url` |
| `custom_headers` / `LLM_CUSTOM_HEADERS` | `headers` |
| `request_tags` / `LLM_REQUEST_TAGS` | `request_tags` |
| `request_models` / `PHOENIX_LLM_REQUEST_MODELS` | `names.overrides` (or `names.add_prefix` / `strip_prefix`) |
| `default_model` | `[routing].default_model` |

Tip: keep the legacy plan names (`codex`, `anthropic`, `openai_responses`,
`openai_chat_completions`) for the plans that replace them. Existing
conversations, workers and tiers are pinned to those names and keep working; a
renamed plan leaves them failing until you switch them.

`--validate-user-config` checks the schema, the `[llm]` / `[access]` rule,
every plan reference in routing, names and filters, and that every `[agents]` /
`[tiers]` `connection` names a declared plan or `mock`. It does not check
environment variables; startup does.

## Legacy provider and gateway settings (`[llm]`)

Used only when the file has no `[access]` section.

Configure a credential helper, provider endpoints, custom headers, request tags,
or default model in the same file using an optional `[llm]` table:

```toml
version = 1

[llm]
api_key_helper = "my-auth-helper token"  # runs are stopped after 15 minutes
api_key_helper_ttl_ms = 7200000
auth_header = "bearer" # "bearer" or "api_key"
default_model = "google/gemini-4-neon"
anthropic_base_url = "https://gateway.example.test/anthropic/v1/messages"
openai_chat_completions_base_url = "https://gateway.example.test/openai/v1/chat/completions"

[llm.custom_headers]
X-Org = "eng"

[llm.request_tags]
team = "ide"

[llm.request_models.openai_chat_completions]
"google/gemini-4-neon" = "google/gemini-4-neon"
```

Environment variables (`LLM_API_KEY_HELPER`, `ANTHROPIC_BASE_URL`, `DEFAULT_MODEL`,
etc.) override `[llm]` per field when set and non-empty. Static API keys
(`anthropic_api_key`, `openai_api_key`) are rejected in TOML; store them in
macOS Keychain (via `Phoenix.app`) or environment variables.

## External model definitions

Add third-party models independently of the built-in catalog with top-level
`[[models]]` entries in this same file:

```toml
version = 1

[[models]]
id = "glm-5-3-flash"
backend = "openai_chat_completions"
family = "Z.ai"
description = "GLM 5.3 Flash via AI Gateway"
context_window = 1048576
max_output_tokens = 131072
recommended = false
supports_tool_search = false
```

Use the limits and request spelling verified for your provider route. `api_name`
is optional and defaults to `id`. The accepted backends are `anthropic`,
`openai_responses`, and `openai_chat_completions`. The fields match the external
JSON model format described in the [README](../README.md). Output limits must be
positive and smaller than the context window; unknown fields, duplicate external
IDs, or an invalid entry reject the entire TOML model section. Built-in IDs keep
their built-in definition. Model definitions still need the corresponding
endpoint and credentials; OpenAI-compatible external models do not use Codex login.

To move from the environment format after installing a binary with TOML model
support, transfer the entries from `PHOENIX_LLM_MODELS` to this file and remove
that environment variable from the repo env files **and the installed service
environment**. For macOS production, deploying once with the variable removed
updates the installed environment. Defining both sources is an error, including
`models = []` together with nonblank `PHOENIX_LLM_MODELS`; no precedence or merge
is implied. If there is no `models` section, the environment format remains usable.

Once migrated, edit this TOML file and run `./dev.py prod restart` on macOS.
Phoenix reads the file directly at startup, so later model edits require no
rebuild or redeployment. For development use `./dev.py restart`. Check
`phoenix-client.py --api-url <instance> --list-models` against the target instance
after restarting. Editing the file alone does not update the running model registry.

Workers/tiers and model definitions share the file but have separate loading
boundaries: creating a new parent runtime reloads worker preferences, not the
server model catalog. Invalid TOML, unsupported file versions, and invalid model
sections stop model-registry initialization with a path-specific diagnostic.

## Worker execution preferences

Candidates are tried in order. An unavailable route is skipped. A reached usable
route with incompatible effort produces a configuration diagnostic rather than
falling back to hide the mistake. Omitting `reasoning_effort` uses that model's
native default. Workers and tiers with no usable choice are not offered to the LLM.

## What the LLM can request

Within each `spawn_agents` task:

- `agent_type: "reviewer"` uses the worker's instructions and default execution.
- `execution: {"type": "tier", "name": "fast"}` selects the configured tier.
- `execution: {"type": "model", "model": "gpt-6.2-sol", "connection": "codex", "reasoning_effort": "high"}` selects an exact route.

A worker can be combined with one execution selector. The selector replaces its
execution preferences while keeping its instructions. Without a worker's candidate
list or an explicit selector, the child inherits the parent's exact model, access plan,
and effort. An exact model choice never silently falls back.

Workers do not contain `mode`, `tools`, or permissions. The spawn request asks
for authority separately and Phoenix enforces the parent's workspace limits.

## Moving existing agents

Copy the desired instructions and description into an `[agents.NAME]` entry.
Replace a single default model with an ordered list of model/connection/effort
candidates. Omit old mode, tools, and skill-link fields; reusable expertise belongs
in Skills. Phoenix does not scan `.claude/agents` or `.agents/agents`, merge those
files into this catalog, or modify them automatically.
