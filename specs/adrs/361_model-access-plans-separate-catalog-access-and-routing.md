# ADR-361: Model access plans separate catalog, access, and routing

- **Status:** Accepted
- **Date:** 2026-12-05
- **Affects:** REQ-LLM-003, REQ-LLM-003a, REQ-LLM-003d, REQ-LLM-004c, REQ-LLM-004l, REQ-LLM-014, REQ-LLM-015, REQ-LLM-016, REQ-LLM-017, REQ-LLM-018, REQ-AG-005, REQ-AG-010, REQ-AG-012, REQ-SA-007; `llm.allium` `AccessPlan`, `ListingState`; `agents.allium` `RouteIdentity`

## Context

`ModelRegistry` keys one service per model ID, so every model has exactly one route. One `LlmConfig` holds a single credential helper, auth style, header set, request-tag set and backend-keyed request-name table, shared by every backend; the only multi-route case is the Codex login flag. A user who has Codex OAuth, an OpenAI key for quota overflow, a Google key and a company gateway cannot say which account serves which model, cannot scope a gateway's headers to the gateway, and cannot run the same model through two accounts.

Root conversations persist no route: `conversations.model` is re-resolved on every runtime build, so a configuration change or a restart can move a live conversation to another account. Only sub-agents pin a connection, in a side table `sub_agent_execution_routes`. Model discovery runs once, blocks startup, and decides which models exist at all. `upgrade-model` can change the model but cannot express "same model, different route".

Existing `[llm]` / environment / `codex-auth.json` setups must keep producing the same requests, and live provider-private replay must survive the upgrade.

## Options considered

1. **Extend `[llm]` with per-backend tables.** Small diff. Still one route per model, and headers, tags and helpers stay keyed by backend rather than by billable account.
2. **Put URLs and auth on `[[models]]` entries.** Each model names its route. Mixes what a model is with how it is reached; the same model through two accounts needs two catalog entries with different IDs, which breaks capability lookups, sub-agent qualification and history.
3. **Three layers: catalog, access plans, routing (chosen).** The catalog says what a model is. An access plan (`[access.<name>]`) is one authenticated, billable route with its own endpoints, auth, headers, tags, name translation, filters, output caps and listing. `[routing]` orders plans per model, family and default. A conversation targets `(model, access_plan)`.

For each sub-decision the rejected alternative is listed with it below.

## Decision

Adopt option 3, with these rules:

- **Legacy synthesis is byte-identical.** Without `[access]`, Phoenix builds plans `codex`, `anthropic`, `openai_responses`, `openai_chat_completions` and `mock` from `[llm]` and the environment. Model, plan, request name, endpoint, header style, headers, tags and route key equal the pre-plan routes, and each model keeps at most one route. Multi-plan routing for one model is opt-in through `[access]`; synthesizing an extra OpenAI-key plan automatically would bill the wrong account when Codex fails to load.
- **Mixing fails fast.** With `[access]`, any `[llm]` table and any non-empty legacy routing env var (`LLM_API_KEY_HELPER`, `LLM_API_KEY_HELPER_TTL_MS`, `LLM_AUTH_HEADER`, `LLM_CUSTOM_HEADERS`, `LLM_REQUEST_TAGS`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OPENAI_RESPONSES_BASE_URL`, `OPENAI_CHAT_COMPLETIONS_BASE_URL`, `PHOENIX_LLM_REQUEST_MODELS`) is a startup error naming the replacement plan field. Warning and ignoring was rejected: a silently ignored `ANTHROPIC_BASE_URL` sends traffic somewhere the user did not intend.
- **No `keychain` auth kind.** The server has no Keychain code; `Phoenix.app` keys already arrive as environment variables (`env`), and any other Keychain item works through `helper` with `security find-generic-password -s <item> -w`. A native kind can be added when a need appears.
- **Endpoints are explicit.** `env` and `helper` plans name every endpoint they use; there are no implied official URLs. An official provider endpoint declared on a plan behaves exactly like direct provider access.
- **Route key suffix only for declared plans.** `continuation_route_key` appends `:access=<plan>` for declared plans, so a plan change always retires provider-private replay. Synthesized plans keep the pre-plan key, so upgrading Phoenix does not retire live replay.
- **Listing filters advertising, never execution.** A plan's `models_url` listing is refreshed in the background and never blocks startup or starts an interactive helper. It decides which routes are offered for new selections; an already-pinned route always executes and the provider answers honestly. A listing that matches none of a protocol's routes is ignored for that protocol, and a failure after success keeps the last good listing.
- **Every conversation persists its plan** in `conversations.access_plan`; the sub-agent side table is folded into it and dropped, leaving one representation. New conversations pin at creation.
- **Rows that predate the column are pinned lazily** at their first runtime build, with a conditional update to the model's default route (in legacy mode, exactly the pre-plan route). Leaving them to follow routing on every build was rejected: a mid-turn restart could then switch plans.
- **Continuation successors inherit by predecessor lookup at lazy pin.** A successor created without a plan resolves to its predecessor's plan when that plan still serves the model, instead of continuation writing the plan into the successor row. Continuation stays a single-purpose path and the inheritance rule lives in one place, next to the lazy pin.
- **The plan is read through a separate accessor**, not added to the generic conversation row read. Migration fixtures that predate the column exercise the current read code; widening the generic row read would break them.
- **No automatic failover.** Retries, overload retry, quota and auth failures stay on the pinned plan. A pinned plan that no longer serves the model fails naming the plans that do; the user switches between turns through the admitted model switch.

## Consequences

- **Positive:** one model can run through several accounts, chosen per conversation; headers, tags and helpers reach only their own plan's endpoints; startup no longer waits on listings; a conversation's account is stable across restarts and configuration edits.
- **Negative:** declared mode requires removing shell-exported legacy variables; renaming or removing a plan strands conversations pinned to it until the user switches; the macOS app edits only `[llm]`, so declared mode is hand-edited; downgrade needs a matching database restore (ADR-230).
- **Neutral:** `connection` in agent, tier and spawn configuration keeps its field name and now names a plan. Listings are in memory only and are refetched after a restart.

## References

- ADR-230 (macOS deployment and downgrade), ADR-301 (direct Google tool-result images).
- `phoenix_llm::access`, `ModelRegistry::default_route_for`, `ModelRegistry::route_is_advertised`, `registry/listing.rs`, `continuation_route_key`, `upgrade_conversation_model`, `RuntimeManager` lazy pin via `pin_conversation_access_plan_if_unset`.
- `specs/llm/requirements.md`, `specs/llm/llm.allium`, `specs/agents/requirements.md`, `docs/agents-config.md`.
