# LLM Provider - Executive Summary

## Gemini Helium

`google/gemini-helium` uses Google's Gemini Developer API Chat endpoint or an
explicitly opted-in compatible gateway. It has a 1,048,576-token shared context
and a 65,536-token output ceiling per request. The Developer API takes
`minimal`, `low`, `medium`, `high`, and `xhigh` in top-level `reasoning_effort`
without thought summaries. Gateways take only `low`, `medium`, and `high` in
both modes; marked thought summaries count only as stream progress. An unset
override leaves Helium at native `HIGH`.
[ADR-384](../adrs/384_opt-in-to-gemini-helium-gateway-routes.md) records why.

Helium retains the single-Work-child limit as a parent. Runtime tests
`gemini_helium_resolves_exact_and_named_work_children`,
`gemini_helium_explicit_selection_rejects_wrong_plan_and_effort_before_admission`,
and `gemini_helium_parent_advertises_and_enforces_one_work_child_per_call`
cover exact selection and admission. No live Helium account entitlement,
Datadog alias, or gateway wire behavior is verified. See the
[configuration examples](../../docs/agents-config.md#gemini-helium).

## GPT-6.3 Astra

Phoenix offers `gpt-6.3-astra` through the direct OpenAI Responses API and the
Codex bridge. The model supports Fast, reasoning effort from low through max,
and a 128,000-token output ceiling. The context window is 1,050,000 tokens on
the direct route and 272,000 on Codex. An unset effort uses the provider's
default. The model's request-level pricing threshold means historical cost is
unknown from turn totals. [OpenAI model reference](https://developers.openai.com/api/docs/models/gpt-6.3-astra) · [Codex model catalog](https://learn.chatgpt.com/docs/models)

A live Codex probe completed native tool discovery, a tool round trip, and
the first request of a follow-up turn over both HTTP/SSE and WebSocket.

On their official Responses routes, GPT-6.2 and GPT-6.3 Astra have a separate
922,000-token input ceiling. Request planning applies it even when the access
plan reserves less than 128,000 output tokens. [GPT-6.2 Astra limits](https://developers.openai.com/api/docs/models/gpt-6.2-astra) · [GPT-6.3 Astra limits](https://developers.openai.com/api/docs/models/gpt-6.3-astra)

Built-in Astra parents qualify for parallel Work by lineage under
[ADR-378](../adrs/378_qualify-astra-lineage-for-parallel-work.md).
`tool_definition_uses_one_qualification_for_description_and_schema` verifies the
effective `spawn_agents` description and schema.
`qualified_parent_model_admits_multiple_luna_work_children` verifies batch
admission for both Astra models. Unqualified parents retain sequential Work
admission.

### Astra parallel Work probe (2026-12-14)

A disposable Phoenix server used native Codex auth with `gpt-6.3-astra` as
the Direct parent and both children. Parent transcript
`4bb0978f-0dea-46ca-99b9-9c0d357a6d04` made one `spawn_agents` call with
two Work tasks. Batch `69091f20-4130-4701-853d-25fa7621aafb` recorded
`parallel_work_qualified = 1` and dispatched the children 12 microseconds
apart.

| Child transcript | Assigned file | Observed command window (UTC) |
| --- | --- | --- |
| `8f0cfc29-5225-4f4e-8d80-8584518da879` | `alpha.txt` | 14:20:45–14:21:10 |
| `31a0c8eb-e259-4f03-a1af-16b9f99953f1` | `beta.txt` | 14:20:45–14:21:10 |

The files recorded a 25-second overlap at one-second precision and carried
their distinct child markers. Both write-capable children ended through
`submit_result`, and the parent accepted both terminal results.

## Model catalog verification (2026-11-20)

Built-ins include GPT-6.2 Astra, GPT-6.2 Sol, GPT-6.1 Terra, Claude Fable 5.2,
and Claude Haiku 5.5. Opus 5.5, Sonnet 5.5, and GPT-6 Luna were already present.
The product default is GPT-6.2 Sol. OpenAI additions use Responses on direct
routes and Responses Lite on Codex, with route-gated Fast and prompt caching.
Fable and Haiku use adaptive thinking binding on the official Anthropic route;
Fable also exposes Fast. Other new-model native tool changes are not advertised.

Metadata is sourced from the [OpenAI model catalog](https://developers.openai.com/api/docs/models),
[GPT-6.2 guide](https://developers.openai.com/api/docs/guides/latest-model),
and [Claude model catalog](https://platform.claude.com/docs/en/models/overview).
GPT-6.2 native effort defaults remain unknown in metadata because the checked
documentation establishes accepted levels but does not establish native defaults.
Provider defaults are preserved by omitting an unset effort override.
Model-contract, registry-registration, and provider-wire fixtures cover these
additions; they do not establish account entitlement or live provider acceptance.

## Built-in catalog prune and GPT-6.2 Sol parallel Work qualification (2026-12-07)

The prune left 13 frontier models plus `mock`:

- Anthropic: Claude Fable 5.2, Opus 5.5, Sonnet 5.5 and Haiku 5.5
- Google: Gemini 4 Neon, Hydrogen, Carbon and Argon, and Gemini 3.8 Flash
- OpenAI: GPT-6.2 Astra, GPT-6.2 Sol, GPT-6.1 Terra and GPT-6 Luna

Twelve superseded models were removed. A persisted pin to one of them resolves
to its explicit replacement (REQ-LLM-003).

Catalog entries and every internal model reference now come from the typed
`BuiltinModelId` / `RetiredModelId` sets ([ADR-365](../adrs/365_prune-superseded-built-ins-and-qualify-gpt-62-sol.md)).
That covers the default, mid-tier and cheap preferences, the coordinator scan
model, the Responses and Anthropic capability gates, usage pricing, parallel
Work qualification and legacy replacement targets. Invariant tests cover:

- catalog membership
- retired-ID absence
- replacement targets
- helper preference membership

At the time of the prune, GPT-6.2 Sol was the only qualified parent. The live
probe below passed. ADR-378 subsequently qualified the built-in Astra lineage.

**Probe setup:** the branch's `phoenix_ide` debug binary ran as a disposable
server with a temporary data directory, a temporary user config and a loopback
port. The config had one helper-authenticated gateway access plan for OpenAI
Responses that served only `gpt-6.2-sol`. Everything was deleted afterwards.

**What happened:** the parent conversation
`00282fbc-0a66-43a6-95d0-25dd37bae263` was a Direct conversation on
`gpt-6.2-sol`. It made one `spawn_agents` call with two `mode: "work"` tasks,
recorded as batch `9802fe0b-78e5-49ab-849f-aaad4ee1fb99` with
`parallel_work_qualified = 1`, admitted at 19:00:43.281Z.

| Child | Dispatched (UTC) | Command window (from file) | Terminal (UTC) | File written |
| --- | --- | --- | --- | --- |
| `2c41f65c-52f0-4547-b7a6-8acec21426f0` (ordinal 0) | 19:00:43.298 | 19:00:46.716 to 19:01:16.725 | 19:01:19.176 | `alpha.txt` (`child-alpha`) |
| `7c19b1ef-aecc-42ca-a040-2fc4fecfe8fd` (ordinal 1) | 19:00:43.299 | 19:00:46.553 to 19:01:16.562 | 19:01:18.634 | `beta.txt` (`child-beta`) |

- Both runs were `write_capable`, ended with `submit_result`, and were
  accepted by the parent.
- Their 30-second write commands overlapped for about 29.8 seconds.
- Each child's transcript references only its own file.
- The parent's stored `spawn_agents` description says Work sub-agents may run
  in parallel for this qualified parent model.

Unit tests check that the effective description, the input schema and runtime
batch admission agree:

- `gpt-6.2-sol` admits multiple Work children.
- `gpt-6.2-astra`, `gpt-6-luna`, the Anthropic and Google built-ins, and every
  retired ID keep the single-Work-writer limit.

The prune initially made conversations pinned to `gpt-6-astra` and
`gpt-5.6-terra` sequential by mapping them to `gpt-6.2-astra` and
`gpt-6.1-terra`, respectively. ADR-378 restores parallel Work for pins
that resolve to the built-in Astra lineage.

## Added-model parallel Work review (2026-11-23)

Superseded for `gpt-6.2-sol` by the 2026-12-07 qualification above and for
`gpt-6.2-astra` by ADR-378.

All added model IDs deliberately retain the unqualified single-Work-writer
parent policy. No new parallel Work qualification is granted by model-family
or version similarity, including for the new default GPT-6.2 Sol.

| Exact resolved parent model ID | Review decision |
| --- | --- |
| `gpt-6.2-astra` | Single Work writer; parallel Work unqualified |
| `gpt-6.2-sol` | Qualified for parallel Work (2026-12-07 probe) |
| `gpt-6.1-terra` | Single Work writer; parallel Work unqualified |
| `claude-fable-5-2` | Single Work writer; parallel Work unqualified |
| `claude-haiku-5-5` | Single Work writer; parallel Work unqualified |
| `google/gemini-4-neon` | Single Work writer; parallel Work unqualified |
| `google/gemini-4-hydrogen` | Single Work writer; parallel Work unqualified |
| `google/gemini-4-carbon` | Single Work writer; parallel Work unqualified |
| `google/gemini-4-argon` | Single Work writer; parallel Work unqualified |
| `google/gemini-3.8-flash` | Single Work writer; parallel Work unqualified |

The exact-ID qualification, effective `spawn_agents` guidance and input schema,
and runtime batch-admission regressions cover these entries. Existing SQLite
admission coverage enforces the single active Work writer across calls. Parallel
Work support requires a separate disposable parent probe with two overlapping
Work children writing separate files under the repository's model-addition
review policy.

## Codex bridge live qualification (2026-11-23)

Phoenix's native Codex login authenticated GPT-6.2 Sol on both HTTP/SSE and
WebSockets. Live testing exposed the bridge's namespaced
`tool_search.tool_search_tool` function representation. The qualified adapter
maps it to native client discovery, retains its complete private envelope, and
returns native schema-bearing `tool_search_output`. Ordinary function history
keeps its original protocol. [ADR-279](../adrs/279_qualify-codex-namespaced-native-search-calls.md)
records this verified representation.

The live adapter probe passed search, deferred function execution, final reply,
and a new turn after private settlement on both transports. The SQLite runtime
probe also passed: its real search handler selected from 65 frozen deferred
schemas, committed native owner/result evidence, admitted and executed the
selected function, and persisted the final `OK`; all three requests used
WebSockets. A random proof value present only in the deferred schema had to be
returned on the first function invocation; the initial request omitted it.
This proves actual schema retrieval rather than a guessed function call. The
deferred function is synthetic; no external MCP service was invoked.

Full LLM unit coverage passed (513 tests), including exact namespace, mode,
argument witness, and ordinary-history negatives. Core coverage (384 tests),
13 discovery persistence tests, and all five runtime provider-policy tests also
passed. Isolated adversarial review of the production fix and an anchored review
of the schema-proof follow-up found no actionable issues. The broad repository
check passed: 13 executed checks, including Rust tests, clippy, bindings,
specifications, dev.py tests, and API end-to-end tests. Six checks were skipped:
four unchanged UI lanes and optional ast-grep/cargo-deny, which were unavailable.
No production deployment is claimed.

## Gemini thought-summary streaming (2026-12-09)

Streaming requests for the five built-in Gemini models on a gateway endpoint now
send `extra_body.google.thinking_config` with `include_thoughts: true` and
`thinking_level` LOW/MEDIUM/HIGH (omitted for the native default) instead of
top-level `reasoning_effort`. Before this change those streams sent no bytes
until thinking finished, so long turns hit 300-second idle cutoffs at
intermediaries. Deltas flagged `extra_content.google.thought` count as provider
and reasoning progress, and their text is dropped. It never streams, persists,
or replays. Message-level text signatures are dropped; tool-call signatures
replay as before. Non-streaming requests and Google's own endpoint keep
`reasoning_effort`. The direct endpoint has not been probed (task 38010), and
showing thinking live is a separate product question (task 38011).
[ADR-369](../adrs/369_stream-gemini-thought-summaries-as-progress-only.md)
records the decision.

The ignored `gemini_gateway_streams_thought_summaries_as_progress` probe ran all
five models at native/low/medium/high on the configured gateway. Every request
was accepted. For 18 of 20, reasoning progress was recorded before or with the
answer text. Carbon and Argon at LOW answered without thinking. On the Gemini 4
models, the first event usually arrived in roughly 1-7 s, up to 14 s before the
first answer text, with event gaps under 9 s. Earlier runs saw Carbon's first
event at 30-120 s, which looks like provider queueing. Gemini 3.8 Flash at LOW and HIGH
sent its summary in the same moment as the answer (about 12 s), so this short
prompt does not show Flash keeping a stream active. With the new request shape,
the existing signed-tool-round and tool-result-image probes passed for every
model in both streaming and non-streaming modes. Unit fixtures cover the
request matrix, rejection of unrepresentable levels, interleaved thoughts and
answer text, a thought-only stream, thoughts before signed tool calls, and
replay without thought text. These short probes do not establish behavior on
turns longer than five minutes. Turns stay bounded by the absolute attempt
deadline (REQ-LLM-011).

Provider TTFT (REQ-LLM-008) runs to the first generation-bearing event, which
is a thought summary on these streams. Gateway Gemini TTFT percentiles drop
sharply at this change even though answer text comes no sooner.
`dispatch_to_first_visible_text_ms` still measures the answer.

## Direct Google tool-result images (2026-11-29)

On Google's own Chat Completions endpoint, tool-result images follow the tool
messages in a user message
([ADR-301](../adrs/301_deliver-direct-google-tool-images-in-a-user-message.md)).
The ignored `gemini_gateway_tool_result_images` probe, pointed at that endpoint,
passed all four Gemini 4 models in streaming and non-streaming modes. Switching
to Gemini while the current turn holds another provider's unsigned tool calls is
rejected by Google for a missing thought signature; Phoenix does not handle it.
No production deployment is claimed.

## Gemini / Anthropic model-switch qualification (2026-11-23)

The running development server reporting build
`13e96eaf91bd545c702ab75fccc9be45ecd69280-dirty` passed a real API conversation through
Gemini 4 Neon → Claude Opus 5.5 → Gemini 4 Neon, with no compaction. Each leg
called `read_file` once on a different temporary file containing a random UUID;
the second and third replies reproduced all earlier values from conversation
history plus their newly read value. Switches used the normal `upgrade-model`
endpoint, preserved the transcript, and reached idle before the next leg.

The stronger run used low / high / low effort and a small private-reasoning
instruction before Opus's tool call. SQLite metadata observation confirmed
active private replay for both `chat_completions` Gemini signatures and
Anthropic's Opus response. All six provider generation requests succeeded over
HTTP/SSE (four Gemini, two Opus). All capacity plans were ordinary with no input
reduction, no continuation message was created, and both private stores were
empty after settlement and at the switches. Conversation:
`3692be2a-d991-45d3-a335-6fbbdd154745`; local metadata-only evidence is
`/tmp/phoenix-live-provider-switch-thinking-report.json`. No private payloads
were inspected or saved in the probe report.

An earlier low-effort run also completed all three tool/history assertions.
Opus emitted no private thinking for that trivial task, motivating the stronger
run. Its records contain six successful generations plus an initial 0-ms auth
error followed by automatic recovery; the initial probe's blanket no-auth-error
assertion rejected that metadata. The stronger run had six successes and no
error outcomes. Neither run qualifies hidden-reasoning continuity across model
changes: Phoenix deliberately retires that state under its current contract.

Current upstream Anthropic guidance recommends retaining complete thinking
across completed turns and model switches so the server can use compatible
blocks, including when switching back. Phoenix's active-exchange-only retention
is allowed outside tool use but differs from that recommendation. Task 41024
tracks a deliberate retention-policy/specification revision. See
[thinking preservation](https://platform.claude.com/docs/en/build-with-claude/thinking#preserving-thinking-blocks)
and [preserved thinking](https://platform.claude.com/docs/en/build-with-claude/preserved-thinking#switch-models-and-back).

## Tool discovery integration (2026-11-20)

REQ-LLM-004n and [the discovery contract](tool-discovery.allium) distinguish eager
loading, native Anthropic search, OpenAI hosted search, OpenAI client-executed
search on the Codex bridge, and shared function-based search for Chat routes such
as GLM and gateway Gemini. A surface without an executable local search tool
keeps eager loading. Anthropic's native mechanism remains separate.

The shared selector uses a frozen permitted request catalog. Canonical result
admission validates the query and public names-only summary, then commits typed
schema selections as normalized rows with the owned tool message/state. Full
permissions and actual advertisement remain separate execution checks. Native
Codex result placement avoids adding newly loaded schemas to the leading prefix;
Chat requests add authenticated selected schemas to their function declarations.
Codex native admission requires native-client loading evidence; ordinary search
history remains ordinary and can require a new native search after a mode switch.
[ADR-278](../adrs/278_native-openai-and-shared-local-tool-discovery.md) records the
choice and its costs.

Integration qualification has focused and live evidence. The actual Phoenix
adapter passed hosted search, function execution/continuation, and full
private-envelope replay on the configured Responses gateway in streaming and
non-streaming modes, including a new tool turn after private-envelope settlement.
The shared fallback passed 12 live cases: GLM 5.3, GLM 5.3 Flash, and all four
Gemini 4 models in both modes, with signed private envelopes restored for
continuation. These probes establish configured gateway behavior, not
public-platform entitlement.

Real SQLite/runtime tests passed local and native-client search through tool
execution and reopen/retry, along with schema accounting and all five
`provider_tool_policy_tests`. Focused core, tool-context, registry, and persistence
tests also pass. All 509 LLM library tests pass, including actual mock HTTP/SSE
and WebSocket native-client exchanges. The WebSocket fixture verifies exact
continuation suffixes and stable leading tools. Independent review found a
missing withdrawal notice for historical native schemas; the fix and both wire
regressions passed review. Phoenix-native Codex credentials were unavailable for
a live bridge probe and no other app's credentials were borrowed.

The broad check reported one failed check (the Rust test stage); other executed
checks passed, including end-to-end, clippy, bindings, and specifications. UI
lanes were unchanged and skipped; optional ast-grep/cargo-deny were unavailable.
The Rust stage passed
6,339 of 6,342 tests. The replay migration test's outdated pending-count
assumption was fixed and all five owning replay tests pass. The two browser
lifecycle failures passed isolated reruns and the whole browser integration
file (37/37, Chrome enabled); their broad-run cause remains unproven and is
tracked in task 41021. Task 41022 tracks the lost original failure diagnostics.
No production activation is claimed.

## Google gateway verification (2026-11-20)

Gemini 4 Neon, Hydrogen, Carbon, and Argon register under Google when a Chat
Completions endpoint is configured. Their `google/` request spellings and
1,048,576 context / 65,536 synchronous output limits match the checked gateway
catalog, maintained gateway route reference, and Google model documentation.
The common low/medium/high effort controls are exposed with unknown native
defaults; extended effort names differ between the Google and gateway contracts
and are not inferred. Sol 6.2 is the product default; explicit choices remain intact.

The original Neon probe completed its first tool call but failed continuation
with HTTP 400 after dropping `extra_content.google.thought_signature`. Exact
signature replay made that exchange succeed. Phoenix's real adapter then passed
complete tool rounds for all four models in both streaming and non-streaming
modes. The opt-in `gemini_gateway` integration test reproduces that qualification
with synthetic tool data and configured credentials; it is ignored in ordinary
checks to avoid accidental provider charges. No private response payload is saved
as a fixture. These small probes establish tool exchange compatibility, not
long-session quality, long decode, every thinking level, or production activation.

Typed Chat replay shares the existing normalized output-replay persistence with
an explicit protocol discriminator. Signature rows retain exact assistant/call
ownership and public-content witnesses, survive reopen/retry, participate in
canonical receipts, and retire with the exchange. Migration 169 preserves the
existing Responses rows and canonical receipt hashes/timestamps. Provider unit
fixtures cover late streaming signatures, immutable metadata, rewritten-owner
rejection, and accounting for separately reported Gemini reasoning tokens.
The built-in Gemini Chat route preserves images returned by screenshot and
read-image tools: in the owning tool-role message on gateway endpoints, and in a
following user message on Google's own endpoint. Route-selection and wire
regressions cover image ordering, error text, remapped model names, and unchanged
text-only behavior for unqualified Chat routes; the opt-in gateway image test
exercises the real adapter with synthetic image content and restored private replay.
The opt-in image exchange covers both image-only and text-plus-image results in
streaming and non-streaming modes across all four models.
The SQLite runtime regression also checks that image-bearing error results retain
their call identity, text, and pixels in follow-up requests after reopen and retry.
Database regressions cover reopen, immutable replay, migration, receipts, and
settlement. [ADR-276](../adrs/276_preserve-gemini-tool-signatures-through-chat-completions.md)
records the integration decision.

## Requirements Summary

The LLM provider abstracts communication with multiple LLM APIs behind a common interface. Users select their preferred model while the system handles backend-specific translation internally. Phoenix supports built-in Anthropic/OpenAI models plus additive user TOML `[[models]]` entries or `PHOENIX_LLM_MODELS` entries that declare a backend (`anthropic`, `openai_responses`, or `openai_chat_completions`), optional wire model name, user-facing family, and output cap. Base URL overrides are exact endpoints, not gateway roots; Phoenix does not append hidden provider path suffixes. With credential-helper auth and base URL overrides, Phoenix can opportunistically query derived `/v1/models` endpoints to filter the configured model set; if listing is unavailable, Phoenix falls back to configured models. In direct API mode, only models with configured API keys or a credential helper are registered. Requests use a common format (system prompt, messages, tools) that gets translated per backend. Model specs also classify reasoning-effort capability as known-native, unknown, or unsupported; explicit per-conversation overrides persist independently from provider-native defaults and are translated only when explicitly selected. Responses are normalized to text blocks, tool use requests, end-of-turn indicators, and usage statistics. Errors are classified into exhaustive named categories plus explicit policies for automatic runtime retry and user-triggered resume. Network failures, transient rate-limit throttles, server errors, and timeouts are auto-retryable; auth failures are not auto-retryable but are user-resumable after credentials are refreshed. Quota exhaustion remains non-auto-retryable but user-resumable after its reset window; context exhaustion remains a non-resumable terminal path. Request observability includes provider-centric TTFT measured from request transmission or dispatch to the first generation-bearing provider event, excluding acknowledgements, pings, metadata-only events, usage-only events, and terminal events. TTFT remains content-free and privacy-preserving, and aggregate analysis keeps provider, model, and transport as first-class dimensions. When traffic routes through the codex backend, Phoenix uses only its native Codex login credential. Authoritative account usage supplies current, weekly, additional-family, credit, and spend-control quota state; 429 responses carrying structured quota state are parsed into a plan-aware terminal error rather than an opaque retryable message.

## Technical Summary

The ChatGPT/Codex-auth backend supports automatic prompt caching with a stable `prompt_cache_key` but rejects GPT-5.6/GPT-6 Astra direct-platform `prompt_cache_options` and explicit breakpoints. GPT-6 Astra and GPT-6.1 Sol are available through direct OpenAI API authentication with their platform limits and low-through-max effort ranges; the Codex route uses Responses Lite, WebSockets, the Codex context cap, and advisory account-scoped catalog discovery. GPT-6.1 Sol uses the published API-native medium effort default; the upstream Codex client's low preset is not treated as a provider-native default. Historical GPT-6.1 Sol pricing remains unknown because request-size thresholds cannot be reconstructed from turn totals. A pinned upstream codex-rs and sanitized live-wire investigation is recorded in [`codex-prompt-caching-investigation.md`](../../docs/research/codex-prompt-caching-investigation.md). Confirmed parity work is tracked separately for Responses Lite request shaping, WebSocket continuation, account-specific model discovery, and stable system-prompt snapshots.

Implements `LlmService` trait with `complete()` method returning `LlmResponse`. Backend implementations translate the common request format to Anthropic Messages, OpenAI Responses, or OpenAI Chat Completions JSON and normalize responses back. Chat Completions streaming requests include usage, preserve tool-call IDs, classify inline errors, reject unterminated streams, and omit private reasoning from normalized visible output. Base URL overrides are exact endpoints; Phoenix does not construct gateway paths. `ModelRegistry` merges built-in specs with additive configured specs, registers only models with an available auth route, and keeps Codex bridge routing scoped to built-in OpenAI Responses models. Its Anthropic built-ins include Claude Sonnet 5.5 with 1M context, 128K output, native high effort, and official-route adaptive thinking with private signed-block replay and prefix-mismatch dropping. Sonnet 5.5 does not advertise Fast. Sonnet 5.5 is priced at $2/$10 input/output; retired Sonnet 5 and 4.6 keep their historical rates for old turns. Its OpenAI Responses built-ins are GPT-6.3 Astra, GPT-6.2 Astra, GPT-6.2 Sol, GPT-6.1 Terra, and GPT-6 Luna. Pins to the 16 retired IDs resolve through the explicit `RetiredModelId::replacement` mappings only when the mapped route is available, while exact operator-configured routes take precedence. Built-in Astra models qualify for parallel Work by lineage, and GPT-6.2 Sol qualifies individually. `LlmError` includes exhaustive `LlmErrorKind` enum (no `Unknown` variant, no catch-all) with separate `auto_retry_policy()` and `user_resume_policy()` methods. `LlmServiceImpl` captures one ten-minute suspend-inclusive provider-attempt deadline across credential resolution and all transport recovery/fallback; `LoggingService` records content-free request correlation, model/provider/transport, duration, retry attempt, classified failures, and token/cache counts on bounded request spans. REQ-LLM-008 now normatively defines provider-centric TTFT from the transport dispatch boundary to the first generation-bearing provider event and requires provider/model/transport aggregates without storing reconstructable provider payloads. The OpenTelemetry layer exports only designated Phoenix spans and no tracing events; local logs retain an independent `EnvFilter`. Streaming diagnostics retain counts and types rather than provider payload, frame, prompt, tool-schema, argument, header, or parser-buffer content. Usage tracking includes input/output tokens and cache statistics for context window computation.

## Status Summary

Tool availability is separated from retained declarations and historical calls. The runtime retains authentic schemas in normalized conversation tables, enforces current execution eligibility, and preserves unavailable-call evidence. Anthropic native changes and Responses private output envelopes survive retries and restart; model switches retire continuation state atomically. Exact supported routes use native controls; compatible routes use advisory restrictions with execution enforcement. Existing conversations initialize declaration retention from authentic live catalogs; missing uncaptured historical schemas require restored catalog access. ADR-084 records this policy.

Coordinator Bash and watch listing publish disjoint closed operation variants under a single request property. A catalog regression checks first-party Responses schema composition, and generated Bash cases verify that provider arguments decode to the existing execution input.

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-LLM-001:** Provider Abstraction | ✅ Complete | LlmService trait with async complete() |
| **REQ-LLM-002:** Backend-Compatible Endpoint Support | ✅ Complete | Exact base URL overrides, no hidden suffix append |
| **REQ-LLM-003:** Model Registry | ✅ Complete | Product default prefers registered GPT-6.2 Sol unless an available explicit DEFAULT_MODEL overrides it. Available-only 15-model frontier catalog (plus `mock`) built from `BuiltinModelId`, discovery bounded by configured specs, exact custom-route precedence, and fail-closed legacy pin mappings. Routes are enumerated per access plan (`ModelRegistry` keyed by `RouteId`); `/api/models` lists each model's `access_plans` in routing order with `default_access_plan`, plus top-level plan credential and listing statuses. |
| **REQ-LLM-003e:** Gemini Helium Routes | Implemented; no live Helium qualification | Direct Developer API and exact gateway opt-in profiles (ADR-384). Route-specific effort, tool signatures, image placement, and listing follow the existing Chat contracts. |
| **REQ-LLM-003c:** External models in user configuration | ✅ Complete | Startup reads XDG TOML directly; shared model validation, atomic TOML rejection, explicit source-conflict diagnostics, edit/reload and worker coexistence tests in `model_config::tests`, plus process-level startup/restart/conflict coverage in `tests/user_model_config.rs`. Migration and macOS restart workflow documented in `docs/agents-config.md`; ADR-269 records source ownership. |
| **REQ-LLM-003d:** Provider and gateway settings in user configuration | ✅ Complete | `[llm]` is read only in legacy mode and synthesizes plans `codex`, `anthropic`, `openai_responses`, `openai_chat_completions`, `mock` (`phoenix_llm::access` legacy synthesis), guarded by the golden route table `registry/legacy_golden_tests.rs`. Declared mode refuses `[llm]` and every legacy routing env var: `each_legacy_env_var_conflicts_with_access_and_names_its_replacement`; `--validate-user-config` checks connections against declared plans: `connections_accept_declared_plans_and_mock` |
| **REQ-LLM-003a:** Model Discovery | ✅ Complete | Legacy plans derive `models_url` from base-URL overrides; matching (including a stripped leading `models/` segment) and per-protocol unhelpful-listing fallback live in `registry/listing.rs`: `listing_strips_a_leading_models_segment_from_listed_ids`, `unhelpful_listing_fallback_is_per_backend_plan`, `legacy_base_url_listing_filters_through_the_same_mechanism` |
| **REQ-LLM-003b:** Typed Model Effort Capability Registry | ✅ Complete | Constructor-validated known-native, unknown, unsupported, and supported-level capability states |
| **REQ-LLM-004:** Request Format | ✅ Complete | LlmRequest with system, messages, tools |
| **REQ-LLM-004n:** Route-Qualified Tool Discovery | ✅ Complete | Hosted gateway, 12 fallback live cases, and live Codex HTTP/SSE/WebSocket plus SQLite runtime with schema-only proof pass. Native namespaced response qualification, ordinary-history negatives, isolated review, and the follow-up broad check pass. Earlier broad-run exceptions are classified above. |
| **REQ-LLM-004o:** Deferred Tools Stay Discoverable | ✅ Complete | `deferred_tool_hint_tests` (mode gating, callable filter, 40-name cap, stable order, continuation projections price the hint); browser tools deferred (`browser_deferral_tests`). Production replay pending (tool-output audit round 7). |
| **REQ-LLM-004a–004e:** Reasoning Effort Lifecycle | ✅ Complete | Native omission, explicit overrides, atomic switches, subagent inheritance, and provider translation |
| **REQ-LLM-004f:** Output Budget Resolution and Reservation | Implemented; qualification in progress | Concrete model output maxima flow through runtime context, ordinary and continuation requests, provider serialization, and reservation. External HTTP definitions require `max_output_tokens`; no effort-based cap or 4k continuation override. Native Codex retains wire omission. |
| **REQ-LLM-004g:** Fast Request Speed | ✅ Complete | Capability-gated per-conversation Standard/Fast selection maps to each supported route's native control: Responses `priority` or direct Anthropic `speed: fast` with its feature header. Effective speed is persisted per turn for historical pricing, successful Anthropic responses must confirm Fast, continuations preserve it, and subagents default to Standard. |
| **REQ-LLM-004h:** Codex Model Discovery and Route Identity | ✅ Complete | Supported built-ins require configured Codex credentials with an identified account, not provider-catalog membership. Account-bound construction excludes missing identity; startup/reload withdrawal and restoration regressions cover admission. Discovery remains advisory and cannot register unknown models or affect direct API registration. Route-native effort capabilities remain distinct. |
| **REQ-LLM-004i:** Tool Availability and Provider Continuation | ✅ Complete | Durable declarations and native events; originating-request admission bound to the actual execution schema, including MCP recovery; provider-specific restrictions; complete active Responses envelopes including assistant phase and lossless terminal fallback; atomic switch settlement and native-prefix rebasing. Provider, SQLite restart, runtime withdrawal, QA, and WebSocket incarnation/incremental replay regressions cover these contracts. |
| **REQ-LLM-005:** Response Handling | ✅ Complete | Public content uses typed blocks. Active Anthropic signed/encrypted blocks use private durable replay state, exact identity/ordinal reconstruction, explicit `drop_block` prefix policy, and content-free diagnostics; private payloads cannot enter public message or error wire shapes. |
| **REQ-LLM-006:** Error Classification | ✅ Complete | Transient throttles, user-resumable quota exhaustion, model overload, provider prompt rejection, terminal refusal responses, and explicit Codex depletion states are classified separately. Refusals discard partial output and do not auto-retry or enter tool continuation. Invalid requests stop automatic retry but permit manual retry/dismiss, including persisted errors; exact access-program rejection coverage spans HTTP/WebSocket classification, state transitions, runtime recreation after model-change eviction, and recovery controls. Client decoding failures use a distinct non-actionable client state. A network error on a plan whose connectivity probe reports it unreachable becomes non-auto-retried, user-resumable `connectivity_unavailable` (REQ-LLM-019). |
| **REQ-LLM-006c:** Output-Token Exhaustion Classification | Implemented; qualification in progress | Chat length, Responses incomplete/max_output_tokens (JSON and SSE), and Anthropic max_tokens produce a distinct non-auto-retryable, user-resumable error before partial tool-call normalization. Synthetic provider regressions pass. |
| **REQ-LLM-006a:** Plan-Aware Quota Messages (Codex Backend) | ✅ Complete | Structured Codex quota normalization, plan-aware resumable messages, and authoritative account quota UI with reset timestamps formatted in the browser's local timezone |
| **REQ-LLM-007:** Usage Tracking | ✅ Complete | Usage struct with token/cache counts; historical cost remains explicitly unknown when per-request context thresholds or route details are not preserved. |
| **REQ-LLM-007a:** Reasoning Token and Effort Observability | ✅ Complete | Provider-reported reasoning tokens and effective effort are tracked without exposing reasoning content |
| **REQ-LLM-008:** Request Observability | ✅ Complete | Provider-centric TTFT is measured at each request-dispatch boundary through the first generation-bearing provider event across Anthropic SSE, OpenAI Responses SSE/WebSocket, and OpenAI Chat Completions SSE transports; content-free per-attempt metrics persist relationally and the usage dashboard reports bounded first-attempt/retry percentiles, threshold rates, trends, and provider/model/transport comparisons |
| **REQ-LLM-008a:** Reasoning Effort in Request Observability | ✅ Complete | Request spans distinguish explicit, known-native, unknown-native, and unsupported effort states |
| **REQ-LLM-009:** Streaming Responses | ✅ Complete | Anthropic Messages, OpenAI Responses, and OpenAI Chat Completions stream into the shared normalized response contract |
| **REQ-LLM-009b:** Gemini Thought Summaries Keep Long Streams Active | ✅ Complete | Gateway-route streaming Gemini requests use `streaming_chat_reasoning_control`; flagged deltas are progress only. Unit: `streaming_gateway_gemini_requests_thought_summaries_instead_of_reasoning_effort`, `streaming_non_gateway_routes_keep_reasoning_effort`, `gemini_thinking_level_rejects_efforts_it_cannot_represent`, `gemini_thought_summaries_count_as_progress_but_never_become_text`, `gemini_thoughts_before_signed_tool_call_replay_only_the_signature`. Live: ignored `gemini_gateway_streams_thought_summaries_as_progress` for the five earlier models. Direct Google requests do not enable summaries. |
| **REQ-LLM-010:** Native Codex Authentication | ✅ Complete | Phoenix-owned OAuth credential is the sole Codex auth source. Provider auth rejection invalidates the exact bearer on the account-bound route, covered by `codex_stream_401_forces_refresh_before_the_next_request` and `account_bound_rejection_forces_refresh_only_for_the_rejected_bearer`. |
| **REQ-LLM-011:** Absolute Provider-Attempt Deadline | ✅ Complete | One ten-minute service deadline includes host suspend and covers credential resolution, WebSocket activity/recovery, HTTP/SSE fallback, body consumption, and normalization without renewal |
| **REQ-LLM-012:** Total and Idempotent Attempt Outcomes | ✅ Complete | Timeout is distinct from cancellation/network failure; terminal capture and persistence are first-winner/idempotent |
| **REQ-LLM-013:** Timeout Outcome Schema Migration | ✅ Complete | Forward migration preserves existing metrics, admits `timed_out`, and retains the closed outcome constraint |
| **REQ-LLM-014:** Canonical Model Identity Is Distinct From Request Addressing | ✅ Complete | Request spelling resolves through the pinned plan's `names` rules (catalog spelling on `codex_oauth`); `PHOENIX_LLM_REQUEST_MODELS` is legacy-only and becomes per-protocol `names.overrides` on synthesized plans. `ModelSpec.id` is the sole value read by capability/transport checks, the picker, and persistence; `RequestModelName` (default from configured `api_name`) carries only serialization, discovery matching, and replay/continuation binding. `PHOENIX_LLM_REQUEST_MODELS` validates its route→ID→spelling map atomically at startup, rejects the Codex route, and is ignored for native-Codex-routed built-ins. Automatic `provider` header inference is removed; explicit custom headers and native Codex account/protocol headers are unaffected. Responses replay and the normalized `model` field bind to the request spelling, not the provider's reported physical name. |
| **REQ-LLM-015:** Access Plans | ✅ Complete | `phoenix_llm::access` (TOML types, validation, `AccessPlanName`, `PlanOrigin`, `RouteId`); per-plan services and helpers in `ModelRegistry::new`, `credential_helper_for_plan`. Optional `connectivity_probe` per plan (REQ-LLM-019); its checker is reached through `connectivity_checker_for_plan`. Tests: `access/tests.rs` (`unknown_and_secret_looking_fields_are_rejected_for_every_auth_kind`, `at_most_one_codex_oauth_plan`, `request_tags_are_rejected_on_official_provider_urls`, `output_caps_must_be_positive_known_and_within_catalog_max`), `access/proptests.rs` (name translation), `registry/access_plan_tests.rs` (`gateway_names_headers_tags_caps_and_shared_helpers`, `route_key_has_access_suffix_only_in_declared_mode`, `declared_google_endpoint_is_direct_gemini`, `blank_env_key_makes_plan_unavailable`) |
| **REQ-LLM-016:** Routing Policy | ✅ Complete | `RoutingPolicy`, `ModelRegistry::default_route_for` / `plans_for_model`; `routing_precedence_is_models_then_families_then_default`, `routing_references_and_duplicates_are_validated`, `routing_families_beat_default`, `home_example_routes_gpt_through_codex_then_openai` |
| **REQ-LLM-017:** Plan Model Listing | ✅ Complete | `registry/listing.rs` background refresher and `ModelRegistry::route_is_advertised`; `listing_filters_advertising_but_not_pinned_execution`, `failure_after_success_keeps_last_good_filtering`, `cold_helper_makes_no_request_until_a_credential_is_cached`, `construction_does_not_wait_for_listing`, `google_models_prefix_is_stripped_and_codex_is_never_filtered`, `listing_request_carries_plan_headers_and_auth` |
| **REQ-LLM-018:** Conversation Model and Access-Plan Target | ✅ Complete | `conversations.access_plan` (migration 201: `migration_201_moves_sub_agent_routes_into_conversation_access_plan`); creation pin (`root_creation_persists_explicit_access_plan`); `RuntimeManager` lazy pin via `pin_conversation_access_plan_if_unset` (`pin_access_plan_if_unset_is_conditional`, `runtime_build_pins_null_access_plan_once_and_never_reroutes`, `continuation_successor_inherits_predecessor_access_plan`); `upgrade_conversation_model` accepts `access_plan` and replans when model or plan changed (`model_upgrade_writes_access_plan_atomically_for_root_and_child`); plan recorded on `turn_usage` and `llm_request_metrics` rows. Web model settings show the selected plan, routing default, auth method, and route capabilities. On a resumable auth error, the banner offers sign-in for the pinned plan and explicit switches to advertised alternatives. A successful sign-in from the banner (`CredentialHelperPanel.onComplete`, `CodexLoginPanel.onSignedIn`, `CodexResetAction.onRedeemed`) resumes once through `ErrorBanner`'s `resumeAfterRecovery`, guarded by Retry/Dismiss/plan switch and `userActionSeq`; `ErrorBanner.test.tsx` `ErrorBanner sign-in recovery` (`resumes exactly once when the sign-in helper completes`, `resumes exactly once when Codex sign-in succeeds`, `does not resume when the helper fails`, `does not resume after the sign-in panel is closed`). |
| **REQ-LLM-019:** Access Plan Connectivity Probe | ✅ Complete | Schema and validation: `ConnectivityProbe` / `ProbeTarget` in `phoenix_llm::access` (`connectivity_probe_kinds_parse_in_table_and_inline_form`, `connectivity_probe_rejects_unknown_fields_and_kinds`, `connectivity_probe_http_bounds`, `connectivity_probe_tcp_and_command_bounds`, `connectivity_probe_timeout_and_message_bounds`, `connectivity_probe_is_allowed_on_every_auth_kind`, `connectivity_probe_debug_omits_url_path_query_and_command_text`; `validate_user_config_file_checks_connectivity_probe`). Checks: `phoenix_llm::connectivity` (`ConnectivityChecker`, `CheckFreshness`, `ProbeOutcome`, `REUSE_WINDOW`, `build_plan_checkers`; `connectivity/tests.rs`: `http_any_response_is_reachable_and_sends_no_credentials`, `http_redirect_is_not_followed_and_expect_status_mismatch_is_unreachable`, `tcp_reachable_and_refused`, `command_exit_status_decides_reachability`, `timeout_kills_the_command_and_returns_promptly`, `concurrent_checks_share_one_run`, `reuse_recent_reuses_within_the_window_and_fresh_reruns`, `plans_with_equal_probes_share_a_runner`, `logs_name_the_display_target_only`; `connectivity_checkers_are_built_once_per_plan_with_a_probe`). Classification: `LlmService::classify_network_failure` → `LlmErrorKind::ConnectivityUnavailable` / `ErrorKind::ConnectivityUnavailable`, `NoAutoRetry` and user-resumable (`network_error_on_unreachable_plan_becomes_connectivity_unavailable`, `network_error_on_reachable_plan_stays_network`, `network_error_without_checker_stays_network`; `connectivity_unavailable_turn_failure_goes_straight_to_error_without_retry`, `connectivity_unavailable_continuation_failure_is_recoverable_without_retry`). Endpoint: `check_plan_connectivity` → `ConnectivityCheckResponse` (`plan_connectivity_check_reports_each_outcome`). Banner: `ConnectivityRecheck.tsx` (`RECHECK_INTERVAL_MS`, `MAX_BACKGROUND_CHECKS`); `ErrorBanner.test.tsx` `ErrorBanner connectivity re-check`. iOS treats `connectivity_unavailable` as resumable. The model list carries no probe status. |

**Progress:** All listed requirements complete.

Active Responses exchanges retain original output envelopes, including assistant phase, through tool rounds, retry, and restart. Settled public history does not yet retain provider-owned assistant phase; that separate limitation is tracked in task 41010. Existing historical tools whose authentic declarations were never captured require catalog reconnection before valid replay.

## Capacity-policy specification

REQ-LLM-004j–004m have backend and UI delivery, bounded deterministic
qualification, and dated incident-scoped production acceptance in completed
task 44018. Shared prepared-request accounting reserves the selected model's
full output allowance; counting has one bounded optional attempt and labelled
fallback. Capacity diagnostics identify deliberate prefix changes. PR #977
merged as `3b602a0b6dd7f92a3304b97c475a66b4eafc2113`. The [PR #979
acceptance account](https://github.com/scottopell/phoenix-ide/pull/979) reports
2026-10-25 native deployment on that commit and successful supported recovery
and ordinary provider/tool rounds for two incident conversations on their
Codex-auth routes, with the full 128,000-token output reservation. Independent
read-only verification in [task 67011](../../tasks/67011-p2-done--coordinator-drive-eval.md)
confirms the committed deployment transaction and running source commit, not
the conversation-level details or all reported validation gates. This is not
cross-provider, measured cache, or semantic-continuity qualification. ADR-146
records the capacity decisions.

The local estimate has separate policies for ordinary requests and compaction.
Both apply a count threshold to the part of the base estimate above 8,192
tokens. The threshold adds 50% for ordinary requests and 105% for compaction.
The ordinary fallback keeps the base estimate. The compaction fallback adds
60% above the same floor. These thresholds share one count budget and preserve
the provider's evidence when a planner pass leaves the input unchanged.

Calibration used production usage from November 20 through December 10, 2026,
joined to the exact dispatched capacity plan and attempt, including cached input.
The sample included 4,485 ordinary requests and 10 compactions with base
estimates of at least 10,000 tokens. A conversation-level split put 1,810
ordinary requests and three compactions in the holdout. A 12% ordinary fallback
margin would have crossed the input limit on 29 fitting holdout requests and
caught zero new over-budget requests in that sample. The 60% compaction margin
caught one otherwise-missed input above the planned budget in each split. It
also crossed the planning budget on one fitting calibration compaction. The
sample includes observed successful requests only. Separately, the two
incident rejections measured about 1.56× and 2.00× the old estimate. The lower
compaction margin preserves more history on routes without counting. The
measured-rejection retry in PR #1464 covers larger errors.

Neon staging's native Vertex count took 215–604 ms for four synthetic tool-free
fixtures. Native count and Chat Completions prompt usage were 43/92 for a short
handoff, 11,292/11,016 for code, 52,677/49,366 for escaped JSON, and 1,153/1,173
for text with an image. These differences support treating a future gateway
adapter's count as an estimate. The planner change uses the existing optional
count interface. Gateway route enablement requires a declared count capability.

Qualification reuses focused fixtures rather than claiming cache performance:
`capacity_diagnostics_prefix_causes_are_multiple_and_content_free` covers a cold
comparison, unchanged appended history, and classified deliberate invalidation;
`skill_catalog_survives_tool_loop_and_refreshes_on_new_input` covers frozen turn
guidance/skill metadata and new-turn refresh. Stale-result tests cover a stable
rendered prefix after clearing, recent images, and original interpretation and
corrections. `sqlite_runtime_anthropic_withdrawal_preserves_failed_exchange_after_reopen_and_retry`
and `native_withdrawal_keeps_prefix_and_replays_original_position` cover live
policy withdrawal and replay ordering. Responses fixtures
`websocket_continuation_requires_exact_prefix_including_server_output` and
`websocket_continuation_resets_on_non_prefix_or_property_change` cover exact
private prefixes and required resets. `upgrade_model_state_guard_tests` covers
permitted changes and rejects in-flight or fenced changes. These fixtures verify
request/state preservation, not model understanding, actual provider cache
residency, cache hit rate, or cross-route reuse. No paid long-session evaluation
has been performed.

The API integration fixture
`accepted_model_switch_recreates_ordinary_request_limits_and_preserves_pressure_input`
qualifies accepted model changes followed by actual ordinary dispatch through the
direct-turn worker: 200,000 context / 16,000 output → 64,000 / 8,000 →
200,000 / 16,000. Each persisted ordinary capacity plan and captured provider
request uses the selected model and full output reservation after runtime
recreation. Additional input pressure after another downgrade produces an
ordinary `needs_compaction` plan and one real summary request using the smaller
model and full 8,000-token reservation. Its original user input remains stored;
the exhausted state contains the mock-generated summary. All seven owning API
model-guard tests pass. These deterministic fixtures do not establish model
understanding, cache hits, or full cross-provider interoperability.

Independent specs-only and implementation reviews are recorded in
`docs/reviews/context-capacity-spec-review.md` and
`docs/reviews/context-capacity-implementation-review.md`; PR #979 records the
subsequent reported integration and scoped production acceptance.
