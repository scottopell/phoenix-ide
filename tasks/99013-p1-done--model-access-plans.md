# Model Access Plans: separate model catalog, access plans, and routing

## Summary

Split LLM configuration into three layers and make a conversation target
`(model, access_plan)` instead of just `model`:

1. **Model catalog** (`models.rs` + `[[models]]`) — unchanged. It describes only what a model
   is (protocol, context window, max output, efforts, tool search), never URLs, auth, or prefixes.
2. **Access plans** (`[access.<name>]`) — each plan is one authenticated, billable route: how it
   authenticates, which endpoint each protocol uses, headers and tags scoped to that plan,
   name translation, which models it serves, output caps for that route, and optional
   live model listing.
3. **Routing** (`[routing]`) — the plan order that decides which plan wins by default when several
   plans serve one model.

The main model picker still shows one row per model. A secondary **"via `<plan>`"** selector
appears only when more than one plan serves the selected model. Plans can change between
turns through the existing `upgrade-model` path, never mid-turn. `connection` in `[agents.*]`,
`[tiers.*]` and `spawn_agents` names an access plan.

Existing `[llm]` / env / `codex-auth.json` setups keep working unchanged. When `[access]` is
absent, Phoenix builds plans named `codex`, `anthropic`, `openai_responses`,
`openai_chat_completions` and `mock` that reproduce today's routes exactly. All code stays
generic: no vendor- or company-specific code or URLs, except the official provider URLs that
already exist in source.

Branch from `origin/main` @ `3ed8a86b8`. Deliver one PR against `scottopell/phoenix-ide`, built as
the ordered commits below. Do not merge, deploy, or release.

## Context: what is wrong today (verified in code)

- `ModelRegistry` (`crates/phoenix-llm/src/registry.rs`) keys `services: HashMap<model_id, service>`.
  Each model has exactly one route. `execution_connection()` derives the connection name from the
  backend (`codex` if `uses_codex_bridge()`).
- `LlmConfig` has one `credential_helper`, one `auth_style`, one `custom_headers`, one
  `request_tags`, and one backend-keyed `RequestModelOverrides`, shared by every backend. The only
  multi-route special case is the `use_codex_auth` boolean.
- **Root conversations persist no connection.** `conversations.model` is re-resolved through
  `registry.get(model)` on every runtime build. Only sub-agents pin a connection, in
  `sub_agent_execution_routes` (migration 097).
- Discovery (`new_with_discovery`) runs once at startup and blocks startup. It derives listing URLs
  from base URLs and only uses an already-cached helper token.
- `upgrade-model` (`handlers.rs::upgrade_conversation_model`) derives the connection through
  `connection_for_model` and cannot express "same model, different route". It already retires all
  provider-private replay unconditionally (`update_conversation_model_and_effort_with_replan`).
  `tool_availability::establish_context` also retires replay whenever
  `continuation_route_key` changes.
- Keychain exists only in `Phoenix.app` (Swift). It injects `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`
  into the sidecar environment. The Rust server has no Keychain lookup.
- Every parser of `config.toml` rejects unknown top-level keys:
  - `phoenix_agents::ConfigFile`, with `deny_unknown_fields`;
  - `phoenix_llm::model_config::ModelConfigFile`, with `deny_unknown_fields`;
  - the macOS `UserConfigTomlParser`, whose root dotted-key allowlist is `models`, `agents`,
    `tiers`.

## TOML schema

### Examples (they go into `docs/agents-config.md` as-is)

Home — Codex OAuth, an OpenAI key for quota overflow, a Google key for Gemini, an Anthropic key:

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
overrides = { "claude-haiku-4-5" = "anthropic/claude-haiku-4-5-20251001" }

[access.gateway.max_output_caps]
"claude-opus-5-5" = 64000

[routing]
default = ["codex", "gateway"]
families = { Google = ["gateway"] }
models = { "gpt-6-luna" = ["gateway", "codex"] }
default_model = "gpt-6.2-sol"
```

### `[access.<name>]` reference

Plan names match `^[a-z][a-z0-9_-]{0,63}$`. `mock` is reserved.

- **`auth`** (required). Tagged by `kind`. No field anywhere can hold a secret value.
  - `codex_oauth` — Phoenix's native Codex credential (REQ-LLM-010). At most one plan may use it.
    It always uses the ChatGPT Codex backend and serves only built-in OpenAI Responses models.
    It rejects `endpoints`, `models_url`, `names` and `request_tags`. It allows `headers`,
    `include`/`exclude` and `max_output_caps`.
  - `env` — `{ var, header? }`. The key is read from the named environment variable when the
    process starts. If the variable is unset or blank, the plan is unavailable and its status says
    which variable is missing; the server still starts.
  - `helper` — `{ command, ttl_ms?, header? }`, the same contract as `api_key_helper`.
    `ttl_ms` defaults to 7,200,000 and must be greater than 0. Plans whose `(command, ttl_ms)` are
    identical share one `CredentialHelper` instance, so a gateway's helper runs once.
  - `header` is `"api_key"` (default) or `"bearer"`. `api_key` sends the protocol's native
    header: `x-api-key` for Anthropic, `Authorization: Bearer` for the OpenAI protocols.
    `bearer` sends `Authorization: Bearer` for every protocol. These match today's
    `auth_header` semantics.
  - **No `keychain` kind.** The server has no Keychain code today. `Phoenix.app` keys arrive as
    environment variables (use `env`). Any other Keychain item works through `helper`, e.g.
    `command = "security find-generic-password -s my-item -w"`. The docs show this recipe.
- **`endpoints`** — exact URLs keyed by `anthropic`, `openai_responses`, `openai_chat_completions`.
  They are used as-is with no path appended (REQ-LLM-002). `env` and `helper` plans must declare at
  least one. There are no implied official defaults: the plan says where it sends traffic. A plan
  serves a catalog model only if it declares an endpoint for that model's protocol.
- **`models_url`** — optional model-listing URL for this plan. Its semantics are under Model listing.
- **`headers`** / **`request_tags`** — sent only on this plan's requests and listing calls.
  - Header and tag keys must not be blank.
  - A header that the plan's auth sets (`authorization`, `x-api-key`, case-insensitive) is
    rejected.
  - `request_tags` are rejected when any of the plan's endpoints is an official provider URL
    (`is_official_*_route`). Official APIs reject unknown body fields.
- **`names`** — request-name translation for this plan:
  - `strip_prefix` and `add_prefix`: each is a string (applies to all protocols) or a table keyed
    by protocol.
  - `overrides`: a table of model ID to exact request name.
  - Resolution order:
    1. A `codex_oauth` plan always uses the catalog spelling (REQ-LLM-014).
    2. Otherwise, an `overrides[id]` entry wins.
    3. Otherwise, take the catalog `default_request_name`, strip the prefix if it is present, then
       add the prefix unless the name already starts with it.
  - An override for an unknown model, for a model whose protocol the plan has no endpoint for,
    or with a blank value is an error.
- **`include` / `exclude`** — model-ID patterns where `*` matches any run of characters.
  - Default `include` is every catalog model whose protocol has an endpoint on the plan.
  - `exclude` is applied after `include`.
  - An exact (no `*`) entry naming an unknown model is an error. A wildcard that matches nothing
    produces a warning.
  - Built-in Chat Completions gateway models (Gemini) stay unregistered on the official OpenAI
    chat endpoint, as today.
- **`max_output_caps`** — model ID to a positive cap that must not exceed the catalog's
  `max_output_tokens`. Effective output limit for the route = `min(catalog max, cap)`. The catalog
  spec is never changed.

Unknown fields are rejected everywhere (`deny_unknown_fields`).

### `[routing]` reference

- `default`: ordered list of plan names. Plans that are declared but not listed come after the
  listed ones, in name order.
- `families`: catalog `family` → ordered plans. `models`: model ID → ordered plans.
  - Precedence is `models` > `families` > `default`.
  - Plans missing from an override list keep their `default` order after it.
- `default_model`: replaces `[llm].default_model` in access mode. `DEFAULT_MODEL` in the
  environment still overrides it.
- Unknown plan names, families or model IDs, and duplicate entries, are errors.
- A model's **default route** is the first plan in its order that currently advertises the model.

### Mixing and backward-compatibility rules

- **`[access]` absent → legacy mode.** `LlmConfig::from_env` builds plans from `[llm]` and env,
  one plan per connection name:
  - `codex`: present when the active Codex auth path resolves.
  - `anthropic`, `openai_responses`, `openai_chat_completions`: built from today's credentials,
    endpoints, auth style, and the shared `custom_headers` / `request_tags` /
    `request_models` / `PHOENIX_LLM_REQUEST_MODELS` (as per-protocol `names.overrides`).
  - `mock`: present when `PHOENIX_ENABLE_MOCK_MODEL=1`.
  - Listing URLs come from `derive_models_url` of each legacy endpoint.
  - Model, connection, request name, endpoint, header style, headers, tags, and route key are
    byte-identical to today, and each model still has at most one route.
  - Codex login keeps today's behaviour: built-in OpenAI Responses routes move from
    `openai_responses` to `codex`. Legacy-mode routing order is
    `codex, anthropic, openai_responses, openai_chat_completions, mock`.
- **`[access]` present → declared mode, and these are startup errors (fail fast):**
  - any `[llm]` table;
  - any non-empty legacy routing env var: `LLM_API_KEY_HELPER`, `LLM_API_KEY_HELPER_TTL_MS`,
    `LLM_AUTH_HEADER`, `LLM_CUSTOM_HEADERS`, `LLM_REQUEST_TAGS`, `ANTHROPIC_BASE_URL`,
    `OPENAI_BASE_URL`, `OPENAI_RESPONSES_BASE_URL`, `OPENAI_CHAT_COMPLETIONS_BASE_URL`,
    `PHOENIX_LLM_REQUEST_MODELS`.

  The error names every offending table or variable and the plan field that replaces it.
  `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`, `[[models]]` / `PHOENIX_LLM_MODELS`, `DEFAULT_MODEL` and
  `PHOENIX_ENABLE_MOCK_MODEL` stay valid. `mock` is still built from its env flag.
- `--validate-user-config` checks the whole file:
  - the schema;
  - the mixing rule for `[llm]`;
  - references from routing, names and filters;
  - `[agents]` / `[tiers]` `connection` values against declared plans plus `mock` (declared mode
    only).

  It does not check env-var presence or legacy env vars. The macOS validator runs with a trimmed
  environment; startup enforces those.
- All three parsers gain `access` / `routing`:
  - `ModelConfigFile` parses them;
  - `phoenix_agents::ConfigFile` treats them as `IgnoredAny`, a typed sink, extending the
    cross-acceptance test;
  - Swift `UserConfigTomlParser` adds them to the root allowlist.

  The macOS `[llm]` editor stays legacy-only. Saving `[llm]` into a file that has `[access]` is
  rejected by the bundled validator with the mixing error. A macOS plan editor is out of scope.

## Model listing (`models_url`)

- Each plan with `models_url` keeps an in-memory `ListingState`:
  - `NotConfigured`;
  - `Pending`;
  - `Listed { ids, fetched_at }`;
  - `Failed { last_good: Option<Listed>, error, at }`.
- **Non-blocking.** Startup registers all statically eligible routes and never waits for a
  listing. One background task per registry:
  - fetches each listing plan right away, then refreshes every 15 minutes;
  - refreshes as soon as that plan's helper becomes `Valid`;
  - uses a 10 s timeout and no retry storm (it retries on the next tick, every 60 s, only after a
    failure);
  - never starts or waits for an interactive helper, using `cached_credential()` only, as today;
  - skips while auth is cold.
- **Matching** follows today's `spec_matches_discovered_model`, per route: the listing contains
  the plan-translated request name, the model ID, `{protocol}/{id}` or `{protocol}/{request}`.
- **Advertising rule.** A route is advertised iff it is statically eligible and one of these
  holds:
  - the plan has no listing, or its listing is `Pending`, or it is `Failed` with no last-good
    result;
  - the listing matches the route;
  - the listing matched none of the plan's routes for that protocol ("unhelpful listing": fall
    back for that protocol and log a warning, REQ-LLM-003a).

  After a successful listing, a later failure keeps the last good result.
- Advertising decides what the picker, `/api/models`, the spawn schema and new selections
  (create, upgrade, spawn) accept. **Execution of an already-pinned route is never blocked by
  listing.** The provider answers honestly.
- `codex_oauth` keeps the advisory Codex catalog (REQ-LLM-004h). It never filters, and an account
  change during discovery is never published under the other account.
- `/api/models` reports each plan's listing state, so the UI can say "listing failed, showing
  configured models".

## Registry and runtime changes

- `phoenix-llm`:
  - New `access` module:
    - TOML types and their validation;
    - legacy synthesis into a `Vec<AccessPlan>`;
    - `AccessPlanName` newtype;
    - `PlanOrigin::{Synthesized, Declared}`;
    - `RouteId { model, plan }`;
    - `RoutingPolicy`;
    - `ListingState`.
  - `LlmConfig` keeps its legacy fields, which become the legacy source, so the existing registry
    tests keep compiling, and gains `access: Option<DeclaredAccess>`.
  - `ModelRegistry` holds:
    - `catalog: HashMap<id, ModelSpec>`;
    - `plans`;
    - `routes: RwLock<HashMap<RouteId, Arc<dyn LlmService>>>`;
    - `routing`;
    - the listing states.
  - Each `LlmServiceImpl` is built from its plan's auth, endpoints, headers, tags, request name and
    output cap. Nothing is shared across plans.
- **API reshaping** (method names may differ, the behaviour may not):
  - `get(model)` becomes `default_route(model) -> Option<RouteSelection { model, plan, service }>`.
  - `get_execution_service(model, plan)` stays.
  - Capability queries take a `RouteId`: `context_window`, `effort_capabilities`,
    `supports_service_tier`, `effective_service_tier`, `supports_effort`, `effective_effort`, and
    `output_token_limit` (which applies the cap).
  - `available_execution_routes()` returns advertised routes in routing order.
  - `connection_for_model` is removed.
  - `get_cheap_model_with_id` / `get_mid_tier_model` return `RouteSelection`, used by title
    generation, name regeneration and chain QA.
  - `reload_codex_credential` rebuilds only the `codex_oauth` plan's routes. In legacy mode it also
    applies today's displacement. With no `codex_oauth` plan it is a no-op that logs one line.
- **Route key.** `continuation_route_key` appends `:access=<plan>` for declared plans only.
  - Synthesized legacy plans keep today's key, so upgrading Phoenix does not retire live replay.
  - A plan change therefore always changes the route key, and `establish_context` retires
    provider-private replay (thinking signatures, encrypted reasoning, continuation IDs) even
    outside `upgrade-model`. Example: two plans that share an endpoint but use different keys.
- **Helpers per plan.** `AppState` / runtime hold `credential_helper_for_plan`.
  - The executor's "wait for credential recovery" uses the conversation's plan's helper.
  - `/api/credential-helper/run` accepts `?plan=`. The default is the single helper plan; with
    several, a missing `plan` is a 400.
  - Auth errors name the plan and the cause, e.g. `access plan 'google': GOOGLE_API_KEY is not
    set`.
- **No automatic failover**, ever. Retries, overload retry, quota errors and auth failures stay on
  the pinned plan (REQ-LLM-004h).

## Conversation identity and persistence

- **Migration N** (next number):
  - `ALTER TABLE conversations ADD COLUMN access_plan TEXT CHECK (access_plan IS NULL OR length(trim(access_plan)) > 0)`.
  - Copy `sub_agent_execution_routes.connection` into it.
  - `DROP TABLE sub_agent_execution_routes`. One representation of the plan; no parallel table.
  - Add a nullable `access_plan` to `product_creation_jobs` (the table holding `model`) and to
    `turn_usage` and `llm_request_metrics`. Historical rows are NULL: true absence, no backfill
    owed.
  - `request_capacity_plans.connection_id` carries the plan name, as it does today.
  - Downgrade needs a matching DB restore (ADR-230). The migration tests cover the data copy and
    the drop.
- **Every new conversation is pinned at creation:** the explicit `access_plan` if given, otherwise
  the model's default route. This covers root, product-creation, seeded, continuation and
  sub-agent conversations.
  - Continuation successors inherit the parent's plan.
  - A sub-agent with no selector inherits the parent's exact `(model, plan)`. This fixes today's
    "first route with the same model".
- **Pre-migration NULL rows** are pinned lazily at the first runtime build. The pin is a
  conditional `UPDATE … WHERE access_plan IS NULL` to the model's default route, which in legacy
  mode is exactly today's route. From then on a restart, even mid-turn, uses the same plan.
- `ConvContext`, `RegistryLlmClient`, `FrozenServiceClient` and `SubAgentSpec` always carry an
  `AccessPlanName`. The `with_connection(None)` → `registry.get(model)` path is removed.
- **Pinned plan unavailable** (removed, renamed, missing credential): the turn fails with an
  honest error such as `gpt-6.2-sol is unavailable via 'codex'; available via: openai`. The
  conversation is never rerouted silently. The user switches through the picker, which is allowed
  from `Error`.
  - Docs advise keeping legacy plan names (`codex`, `anthropic`, …) when moving to `[access]`, so
    existing conversations keep working.
- **Federation:** plan names are local to each instance. Federated create sends no plan; the
  remote instance applies its own routing.

## API / wire changes

- `GET /api/models`:
  - Each `ModelInfo` adds:
    - `access_plans: [{ plan, context_window, effort_capabilities, service_tier_capabilities }]`,
      in routing order;
    - `default_access_plan`.
  - Existing model-level fields keep the default route's values, so old clients keep working.
  - The response adds `access_plans: [{ name, auth_kind, credential_status, listing_status }]`.
  - The top-level `credential_status` becomes the aggregate over helper plans, worst first:
    failed > required > running > valid. With one helper it is identical to today.
- `CreateConversationRequest`, `CreateProductConversationRequest` and `UpgradeModelRequest` gain an
  optional `access_plan`.
  - It is validated against advertised routes. An unknown or unadvertised route is a 400 that
    lists the plans that serve the model.
  - Effort and Fast are revalidated against the route.
  - Upgrade with `access_plan` omitted: same model keeps the current plan; a different model takes
    the target model's default route.
  - The product-creation idempotency comparison and `immutableCreationIntent` include the plan
    only when it is set, so old stored intents hash the same and the store version is not bumped.
- `update_conversation_model_and_effort_with_replan` writes `conversations.access_plan` for every
  conversation in the same transaction, replacing the sub-agent-only upsert.
- Conversation JSON (`ConversationResponse` / `EnrichedConversation`), the SSE conversation
  payloads and the local update action gain `access_plan: string | null`.
  - Run `./dev.py codegen` for any ts-rs types touched.
  - Hand-written `ui/src/api.ts` types are updated alongside.
- `phoenix-client.py`:
  - `--list-models` shows each model's plans, default first.
  - `--access-plan` selects one at creation.
  - REQ-CLI-008 is updated.
- iOS decodes no model fields: no change, confirmed by grep.

## UI (Option B: model-first)

- New-conversation picker (`SettingsFields`) and in-conversation dialog (`StateBar`):
  - One row per model, unchanged.
  - When the selected model has more than one advertised plan, a compact `via [plan ▾]` select
    appears next to effort. It defaults to the routing default, or to the current plan when the
    model is unchanged.
  - The UI sends `access_plan` only when the selected plan differs from that default.
  - Effort and Fast options follow the selected route's capabilities.
- **Active plan display:**
  - The StateBar trigger shows `model · via plan` when the model has more than one plan or the
    pinned plan is unavailable.
  - `SubAgentTaskDetails` shows `Plan:`.
  - Per-turn rows on the Usage page show `via plan` when it is recorded.
- **Errors:**
  - For quota, rate-limit and auth errors, when another advertised plan serves the same model,
    `ErrorBanner` offers "Switch to `<model>` via `<plan>`". It goes through the existing
    upgrade path, so admission rules apply.
  - The error text names the plan.
- `LlmStatusBanner`: with several helper plans, it names the plan that needs sign-in and runs
  `/api/credential-helper/run?plan=`.

## Sub-agents, tiers, scanner

- `ExecutionSelection::Model.connection` and the TOML candidate `connection` keep their wire
  field name. The value is a plan name, typed as `AccessPlanName` in Rust.
- The spawn schema lists one `oneOf` option per advertised `(model, plan)` route, so multi-plan
  models appear more than once. It stays byte-stable.
- The description says "connection = access plan".
- `subagent_qualification` stays keyed by model ID. No catalog models change, so no model-addition
  probe is needed.
- Coordinator scanner (`coordinator_scanner/model.rs`):
  - It picks the first plan, in routing order for `gpt-6-luna`, whose service passes the existing
    eligibility check (Codex bridge or official direct Responses with the exact outbound name).
  - The `coordinator_scan_work.connection` column keeps its two values, which now mean the route
    class (`ScanConnection`), so its schema is unchanged.
  - The plan identity already reaches the binding through `endpoint_hash` (route key).

## Specs, ADR, docs

- **New ADR 362**, "Model access plans separate catalog, access, and routing". It records:
  - the three-layer split;
  - legacy synthesis with byte-identical routes;
  - fail-fast mixing;
  - no `keychain` kind;
  - lazy pin of NULL rows;
  - no automatic failover;
  - explicit endpoints;
  - route-key suffix only for declared plans;
  - listing that filters advertising, never execution.

  Index it in `specs/adrs/README.md`.
- **`specs/llm/requirements.md`:**
  - New REQ-LLM-015 (Access plans), REQ-LLM-016 (Routing policy), REQ-LLM-017 (Plan model
    listing), REQ-LLM-018 (Conversation `(model, plan)` target and between-turn switching).
  - Revise REQ-LLM-003, 003a, 003d (legacy-only and mixing rule), 004c, 004l and 014 (per-plan
    request spelling; `PHOENIX_LLM_REQUEST_MODELS` is legacy-only).
  - `llm.allium`: `AccessPlan`, route resolution, the `ListingState` transitions, and the
    invariants "plan fixed within a turn" and "plan changes only through an admitted model switch".
    Run `allium check`.
- **`specs/agents`:** REQ-AG-010 accepts `[access]` / `[routing]`. REQ-AG-005 / 012: connection
  names an access plan, and inheritance uses the parent's exact plan. Update `agents.allium`
  `RouteIdentity` / `available_routes`.
- **Other specs:** `specs/subagents` REQ-SA-007 wording; coordinator-scanner requirement wording;
  `specs/simple_client` REQ-CLI-008. Update the executives for llm, agents, subagents and
  coordinator-scanner.
- **`docs/agents-config.md`:** an access-plans section (both examples, the Keychain helper recipe,
  the legacy → `[access]` migration guide with a field mapping table, the "keep legacy plan
  names" tip), and a connection list that now says "access plan names".
- Follow `specs/AUTHORING.md` pre-flight. Timeless wording only.

## Commit plan

1. `test:` **golden legacy route table, recorded on current `main` before any refactor.** It
   covers a matrix of legacy configs:
   - Anthropic key;
   - OpenAI key;
   - Codex plus OpenAI key;
   - helper with bearer and base URLs;
   - chat-only gateway;
   - `request_models`;
   - external models.

   For each, it snapshots per model: connection, request name, endpoint, auth style, header set,
   tags, route key, context window, effort and Fast support, and output limit.
2. `feat(llm):` access and routing config types, validation, legacy synthesis, parser
   cross-acceptance (Rust and Swift allowlist), and `--validate-user-config` coverage.
3. `refactor(llm):` registry keyed by `RouteId`, per-plan services and helpers, and the route-key
   suffix. The golden table and all existing registry tests stay green unmodified.
4. `feat(llm):` background plan listing with the advertising rule.
5. `feat(db):` migration (plan column, data move, drop table, usage, metrics, jobs) plus DB API.
6. `feat(runtime):` pin at creation, lazy pin, required plan in the client and context,
   sub-agent exact inheritance, scanner selection, title / QA / name-regeneration routes, and plan
   in usage and metrics.
7. `feat(api):` models, create, upgrade, conversation JSON, credential-helper `?plan=`, codegen,
   `phoenix-client.py`.
8. `feat(ui):` via-plan selector, displays, error-banner switch action, status banner.
9. `docs/specs:` ADR, requirements, Allium, executives, `agents-config.md`.

## Test plan

- **Config.** For each auth kind:
  - unknown or secret-looking fields rejected (`key`, `api_key`, `value`);
  - two `codex_oauth` plans rejected;
  - `codex_oauth` with endpoints rejected;
  - reserved `mock` rejected;
  - bad plan name rejected;
  - routing unknown plan, family or model rejected, and duplicates rejected;
  - include / exclude exact vs wildcard;
  - cap > catalog max rejected;
  - tags on an official URL rejected;
  - auth header in `headers` rejected;
  - `[llm]` + `[access]` rejected;
  - each legacy env var + `[access]` rejected (with the list);
  - agent or tier connection to an undeclared plan fails validate-config.
- **Name translation (proptest):**
  - adding a prefix is idempotent;
  - strip then add;
  - an override beats the rules;
  - `codex_oauth` ignores everything;
  - a translated name never changes the canonical ID or capabilities.
- **Legacy equivalence:** the golden table and the existing ~1,800 lines of registry tests are
  unchanged.
- **Multi-plan.** One model on `codex` and `openai`:
  - the default follows routing (`models` > `families` > `default`);
  - capabilities differ per route (Codex context cap, Fast only on official);
  - a mock HTTP server shows each plan's headers, tags and auth reach only its own endpoint;
  - env plan with a missing variable is unavailable and has a status reason;
  - two plans sharing a helper run the command once.
- **Listing** (mock server):
  - listed routes filter;
  - unhelpful-per-protocol fallback;
  - failure before the first success leaves routes static;
  - a failure after a success keeps the last good result;
  - cold helper means no fetch, and it fetches after the helper turns `Valid`;
  - startup does not wait (registry ready before the listing returns);
  - pinned execution works for a route the listing excludes;
  - Codex is never filtered.
- **DB:** migration moves sub-agent rows into `conversations.access_plan`, roots are NULL, the
  table is gone; product-job idempotency includes the plan.
- **Runtime:**
  - creation pins;
  - lazy pin is conditional and stable across restarts;
  - pinned plan unavailable gives an honest error with no reroute;
  - upgrade to the same model on another plan changes the route key, retires replay and keeps
    history;
  - upgrade rejected mid-turn;
  - sub-agent inherits the parent's exact plan;
  - spawn schema contains multi-plan options and is byte-stable;
  - quota error on `codex` does not fail over;
  - scanner picks an eligible plan.
- **API:**
  - `/api/models` shape, including old fields equal to the default route;
  - create / upgrade with valid, invalid and unadvertised plans;
  - credential-helper `?plan=`.
- **UI (vitest):**
  - the via selector is hidden for single-plan models and shown for multi-plan models;
  - the payload omits the default plan and sends overrides;
  - StateBar and sub-agent displays;
  - error-banner switch action.
- **Swift:** `UserConfigToml` accepts root `access` / `routing` and preserves those sections on
  `[llm]` merge.
- **Delivery:**
  - full `./dev.py check` green (re-run until green, fixing in-scope issues);
  - push, open the PR, every required hosted check green on the final head SHA;
  - independent adversarial review (`phoenix-adversarial-review`) plus Codex / PR findings
    addressed until clean.

## Decisions for reviewer confirmation (recommended option first)

1. **`[access]` with legacy env vars present** → fail fast at startup (recommended). Alternative:
   warn and ignore. Fail-fast prevents a silently ignored `ANTHROPIC_BASE_URL`. The cost is that a
   shell-exported `LLM_API_KEY_HELPER` must be removed after migrating.
2. **Legacy mode stays exactly one route per model** (recommended). Users opt into multi-plan
   (e.g. Codex + OpenAI key for the same model) by declaring `[access]`. Building an extra
   OpenAI-key plan automatically would bring back the "bill the wrong account" risk when Codex
   fails to load.
3. **No `keychain` auth kind.** Use `env` for `Phoenix.app` keys and `helper` with `security …`
   for other items. A native Keychain kind can come later if needed.
4. **Pre-migration conversations are pinned lazily** to today's route at first runtime build.
   Alternative: leave them following routing every time; rejected because a mid-turn restart could
   then switch plans.
5. **Endpoints are explicit for `env` / `helper` plans** (no implied official URLs).

## Out of scope / follow-ups (file with `taskmd new` at the end)

- A plan editor in the macOS app (today it edits `[llm]` only).
- Per-plan usage aggregates on the Usage overview (this task records and shows per-turn plan only).
- An optional `connection` in TOML candidates meaning "use the routing default".
- Persisting listings to disk across restarts.

## Reviewer confirmations and required edge cases

Decisions 1–5 are confirmed as recommended. These edge cases must be implemented and tested:

1. **Switching back to the default plan on the same model.** On `upgrade-model` the UI always
   sends `access_plan` whenever the selected plan differs from the conversation's current plan
   (omission only applies to *create*, where it means "routing default"). Test
   `(model, default) -> (model, alt) -> (model, default)` in both UI and API tests.
2. **Capacity-conflict replan on a same-model plan switch.** `upgrade_conversation_model` runs
   `replan_continuation_failure` when the model *or* the access plan changed (e.g. Codex 272K
   context -> direct 1M context).
3. **Listings that prefix IDs with `models/`.** Google's OpenAI-compatible `/v1beta/openai/models`
   returns IDs like `models/gemini-4-neon`. Matching strips a leading `models/` from listed IDs
   before comparing, so the home `[access.google]` example filters accurately instead of hitting
   the unhelpful-listing fallback. Mock-server unit test required.
4. **ADR-301 direct-Google tool-result images.** Direct-Google detection
   (`generativelanguage.googleapis.com` host) must still recognise an `[access.google]` plan's
   endpoint and deliver tool-result images per ADR-301. Test it through a declared plan.
