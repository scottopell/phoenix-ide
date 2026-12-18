# LLM Provider

## User Story

As a PhoenixIDE server, I need to communicate with various LLM providers so that users can choose their preferred model while the system handles provider-specific details transparently.

## Requirements

### REQ-LLM-001: Provider Abstraction

WHEN server needs to make LLM request
THE SYSTEM SHALL use a common interface regardless of provider
AND translate to provider-specific formats internally

WHEN provider returns response
THE SYSTEM SHALL normalize to common format
AND include usage statistics when available

**Rationale:** Users benefit from model choice without the system needing provider-specific code paths in business logic.

---

### REQ-LLM-002: Backend-compatible endpoint support

WHEN an Anthropic, OpenAI Responses-compatible, or OpenAI Chat Completions-compatible endpoint is configured
THE SYSTEM SHALL use the configured URL as the exact request endpoint
AND SHALL route each model only to an endpoint matching its declared wire format
AND SHALL NOT append hidden provider-specific path suffixes

WHEN no base URL override is configured
THE SYSTEM SHALL connect directly to provider APIs

**Rationale:** Explicit endpoint URLs keep deployment configuration honest and avoid legacy gateway-root path construction.

---

### REQ-LLM-003: Model Registry

WHEN server starts
THE SYSTEM SHALL enumerate available routes per access plan (REQ-LLM-015): a catalog model is available through a plan when the plan has an endpoint for the model's protocol, its credential source is configured, and its `include` / `exclude` filters admit the model
AND make models with no available route inaccessible

WHEN an access plan has a model listing
THE SYSTEM SHALL filter which of that plan's routes are advertised under REQ-LLM-017
AND SHALL NOT delay startup waiting for that listing

WHEN client requests model list
THE SYSTEM SHALL return only models that have at least one advertised route
AND SHALL list, for each model, its advertised access plans in routing order (REQ-LLM-016) with each route's capabilities, and its default plan
AND SHALL report each access plan's credential and listing status

WHEN selecting a product default without an available explicit `DEFAULT_MODEL` override
THE SYSTEM SHALL prefer exact `gpt-6.2-sol` when registered
AND SHALL retain available provider fallback choices when that model is unavailable
AND SHALL NOT replace explicit conversation, task, or specialized worker choices

WHEN the configured product default names a retired built-in model whose exact route is unavailable
THE SYSTEM SHALL use that model's legacy replacement as the product default when the replacement is registered
AND SHALL otherwise fall back as for an unavailable configured default

WHEN user configuration names a retired built-in model identifier that no configured model defines
THE SYSTEM SHALL NOT fail startup or configuration validation for that reason
AND SHALL use the replacement for `[routing].default_model`
AND SHALL ignore, with a logged warning, per-model entries for that identifier in `[routing].models`, exact `include` / `exclude` entries, name overrides, output caps, and request-model overrides

THE built-in OpenAI Responses catalog SHALL contain exactly `gpt-6.3-astra`, `gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6.1-terra`, and `gpt-6-luna`
AND SHALL NOT contain `gpt-5.3-codex`, `gpt-5.4-mini`, `gpt-5.4`, `gpt-5.5`, `gpt-5.6-sol`, `gpt-5.6-luna`, `gpt-5.6-terra`, `gpt-6-astra`, `gpt-6-sol`, or `gpt-6.1-sol`
AND provider discovery SHALL NOT introduce a model that is absent from both the built-in and operator-configured catalogs

WHEN a configured route serves `gpt-6.3-astra`
THE SYSTEM SHALL use 128,000 tokens as the model's output ceiling for request planning (REQ-LLM-004f)
AND SHALL expose its low, medium, high, xhigh, and max reasoning efforts
AND SHALL expose a 1,050,000-token context window on direct Responses routes and a 272,000-token window on the Codex bridge
AND SHALL offer Fast mode on the official OpenAI Responses endpoint and the Codex bridge

THE built-in Google gateway catalog SHALL include `google/gemini-4-neon`, `google/gemini-4-hydrogen`, `google/gemini-4-carbon`, `google/gemini-4-argon`, and `google/gemini-3.8-flash`
AND SHALL use an explicitly configured OpenAI Chat Completions-compatible endpoint with Google provider-family metadata
AND SHALL NOT register these gateway models against the default OpenAI API endpoint

THE built-in Anthropic catalog SHALL contain exactly `claude-fable-5-2`, `claude-opus-5-5`, `claude-sonnet-5-5`, and `claude-haiku-5-5`
AND SHALL NOT contain `claude-opus-4-6`, `claude-opus-4-7`, `claude-opus-4-8`, `claude-sonnet-4-6`, `claude-sonnet-5`, or `claude-haiku-4-5`

THE SYSTEM SHALL derive the built-in catalog, the product default preference, cheap and mid-tier preferences, the coordinator scan model, usage pricing, and parallel Work qualification from one typed set of built-in model identifiers
AND SHALL derive every legacy replacement target from that same set, so that removing or renaming a built-in model cannot leave a stale identifier in any of them

WHEN an exact operator-configured route uses an identifier that is also a legacy built-in identifier
THE SYSTEM SHALL preserve the exact operator-configured route rather than replace its identifier

WHEN resolving a persisted live model pin or named-worker pin whose exact route is unavailable
THE SYSTEM SHALL map `gpt-5.3-codex`, `gpt-5.4`, `gpt-5.5`, `gpt-5.6-sol`, `gpt-6-sol`, and `gpt-6.1-sol` to `gpt-6.2-sol`
AND SHALL map `gpt-5.4-mini` and `gpt-5.6-luna` to `gpt-6-luna`
AND SHALL map `gpt-5.6-terra` to `gpt-6.1-terra` and `gpt-6-astra` to `gpt-6.2-astra`
AND SHALL map `claude-opus-4-6`, `claude-opus-4-7`, and `claude-opus-4-8` to `claude-opus-5-5`
AND SHALL map `claude-sonnet-4-6` and `claude-sonnet-5` to `claude-sonnet-5-5`
AND SHALL map `claude-haiku-4-5` to `claude-haiku-5-5`
AND SHALL require the mapped replacement to be available instead of falling back to the deployment default
AND SHALL NOT drop or substitute an explicit reasoning-effort override the replacement cannot represent
AND SHALL instead fail the turn or worker selection with an error that names the unsupported effort and asks for a supported effort or a reset (REQ-LLM-004c)

THE SYSTEM SHALL preserve the original model identity on historical turns and requests or runtimes whose model was already resolved
AND SHALL derive parallel Work qualification from the resolved built-in model under `specs/subagents/requirements.md` REQ-PROJ-008

WHEN a model specification describes its output capability
THE SYSTEM SHALL treat the model's declared supported output maximum as the authoritative source of its output budget (REQ-LLM-004f)
AND SHALL require that maximum to be a verified catalog fact for every built-in model
AND SHALL reject an operator-configured model on a compatible HTTP backend that carries no declared output maximum with a clear configuration error rather than substituting an invented numeric default

**Rationale:** Per-plan enumeration lets one model be reached through several accounts while each account states exactly which models it serves; listings validate configured models without making model listing mandatory. Explicit compatibility mappings keep live pins deterministic while leaving historical attribution, in-flight work, and operator-defined routes authoritative. The declared output maximum is what sets each request's budget, so an unknown maximum must fail honestly instead of silently manufacturing one.

---

### REQ-LLM-003e: Gemini Helium Routes

THE built-in catalog SHALL include `google/gemini-helium` in the Google family, with 1,048,576 tokens shared by input, thinking, and output and a 65,536-token output ceiling per request (REQ-LLM-004f)
AND SHALL NOT expose Fast, hosted tool search, or Google's native long-decode continuation for this model
AND SHALL NOT prefer it as a built-in default or tier model or qualify it for parallel Work as a parent

WHEN a Chat Completions plan targets `https://generativelanguage.googleapis.com/v1beta/openai/chat/completions`
THE SYSTEM SHALL permit the built-in Helium model on that plan, subject to the usual credential, model filter, and listing rules (REQ-LLM-003, REQ-LLM-017)
AND SHALL default its request spelling to `gemini-helium`

WHEN a plan targets any other Chat Completions endpoint
THE SYSTEM SHALL permit the built-in Helium model only on an explicitly configured compatible gateway with an exact per-model request-name override (`names.overrides` or the legacy request-model map)
AND SHALL apply the same credential, model filter, and listing rules
AND SHALL NOT infer eligibility from a prefix rule, provider listing, or a request-name alias alone
AND SHALL NOT permit the model on the default OpenAI endpoint or the separate Vertex AI OpenAI-compatible endpoint

WHEN publishing or validating reasoning effort for an eligible Helium route, including exact worker and subagent selections
THE SYSTEM SHALL use `HIGH` as the model-native default and omit the explicit level when none is selected
AND SHALL permit explicit `minimal`, `low`, `medium`, `high`, and `xhigh` on the Gemini Developer API, using those values in top-level `reasoning_effort` for both buffered and streaming requests without requesting thought summaries
AND SHALL permit only explicit `low`, `medium`, and `high` on compatible gateways, using top-level `reasoning_effort` in buffered requests and the Google thinking configuration in streaming requests (REQ-LLM-009b)
AND SHALL NOT send `thinking_budget` on either route
AND SHALL reject all other explicit efforts before provider I/O rather than substituting a different value

**Rationale:** The Developer API documents five Chat effort values for Helium. The gateway profile requires consistent effort in both request modes plus marked thought deltas, tool signatures, and tool-result images. A configured spelling opts into that contract; neither the spelling nor a listing proves that the caller's gateway preserves it. Native-only or lossy translation routes do not satisfy it.

---

### REQ-LLM-003c: External models in user configuration

WHEN Phoenix initializes its model registry
THE SYSTEM SHALL read external model definitions from top-level `[[models]]` entries
in the version-1 user file defined by `specs/agents/requirements.md` REQ-AG-010
AND SHALL apply the same model metadata and capability validation as external JSON definitions
AND SHALL require every TOML entry to be valid before accepting that model section
AND SHALL reject unknown model fields and duplicate external IDs with an actionable diagnostic
AND SHALL preserve built-in definitions when an external ID duplicates a built-in ID

WHEN the user file contains a `models` section and `PHOENIX_LLM_MODELS` is nonblank
THE SYSTEM SHALL refuse registry initialization and identify the conflicting sources
rather than merge or silently override them

WHEN the user file has no `models` section
THE SYSTEM SHALL accept external models from `PHOENIX_LLM_MODELS`

WHEN the user configuration file cannot be read or parsed, its version is unsupported,
or its model section is invalid
THE SYSTEM SHALL refuse registry initialization with a diagnostic identifying the configuration file

WHEN the process starts again after a user-file model edit
THE SYSTEM SHALL load the edited definitions directly from that file
AND SHALL NOT require a binary rebuild or deployment environment refresh for that edit
AND SHALL NOT change the running registry merely because the file is edited

**Rationale:** Operators need to refresh third-party model definitions independently
of deployment credentials. One explicit source per installation avoids ambiguous
precedence while startup loading supports a simple edit-and-restart workflow.

---

### REQ-LLM-003d: Provider and gateway settings in user configuration

WHEN Phoenix initializes `LlmConfig` and the user file has no `[access]` section
THE SYSTEM SHALL read an optional `[llm]` table from the version-1 user file defined by `specs/agents/requirements.md` REQ-AG-010
supporting `api_key_helper`, `api_key_helper_ttl_ms`, `auth_header` (`bearer` or `api_key`), `default_model`, `anthropic_base_url`, `openai_base_url`, `openai_responses_base_url`, `openai_chat_completions_base_url`, `custom_headers`, `request_tags`, and `request_models`
AND SHALL reject unknown fields (including static API keys such as `anthropic_api_key` or `openai_api_key`), blank string values, non-positive TTLs, and invalid `request_models` entries with a path-specific diagnostic

WHEN an environment variable corresponding to a `[llm]` field is set and non-empty
THE SYSTEM SHALL prefer the environment variable for that field while continuing to read unset fields from `[llm]`

WHEN the user file has no `[access]` section (legacy mode)
THE SYSTEM SHALL synthesize access plans from `[llm]` and the environment: `codex` when the Codex credential resolves, `anthropic`, `openai_responses`, and `openai_chat_completions` from the configured keys, helper, endpoints, auth header, custom headers, request tags, and request-name overrides, and `mock` when `PHOENIX_ENABLE_MOCK_MODEL=1`
AND SHALL produce, for every model, the same plan name, request spelling, endpoint, auth header style, headers, request tags, and continuation route key as direct backend routing
AND SHALL give each model at most one route, in the order `codex`, `anthropic`, `openai_responses`, `openai_chat_completions`, `mock`

WHEN the user file has an `[access]` section (declared mode)
THE SYSTEM SHALL refuse startup when the file also has an `[llm]` table
AND SHALL refuse startup when any of `LLM_API_KEY_HELPER`, `LLM_API_KEY_HELPER_TTL_MS`, `LLM_AUTH_HEADER`, `LLM_CUSTOM_HEADERS`, `LLM_REQUEST_TAGS`, `ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `OPENAI_RESPONSES_BASE_URL`, `OPENAI_CHAT_COMPLETIONS_BASE_URL`, or `PHOENIX_LLM_REQUEST_MODELS` is set and non-empty
AND SHALL name every offending table or variable and the access-plan field that replaces it
AND SHALL continue to accept `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `[[models]]`, `PHOENIX_LLM_MODELS`, `DEFAULT_MODEL`, and `PHOENIX_ENABLE_MOCK_MODEL`

WHEN `--validate-user-config` runs
THE SYSTEM SHALL check the file's schema, the `[llm]` / `[access]` mixing rule, every plan reference from routing, name translation, and filters, and, in declared mode, every `[agents]` / `[tiers]` `connection` against the declared plans plus `mock`
AND SHALL NOT check environment-variable presence

**Rationale:** GUI-launched deployments such as `Phoenix.app` do not inherit interactive shell exports. Placing non-secret provider and gateway settings in the same version-1 XDG TOML file lets desktop, CLI, and managed installs share one readable configuration while preserving per-field environment overrides and keeping static secrets out of plaintext TOML. Legacy synthesis keeps existing installs producing identical requests; refusing mixed configuration prevents a silently ignored base URL from sending traffic somewhere unintended.

---

### REQ-LLM-003a: Model Discovery

WHEN a synthesized legacy access plan has a provider-compatible exact endpoint override
THE SYSTEM SHALL derive that plan's model-list URL from the endpoint, and listing then follows REQ-LLM-017

WHEN deriving a model-list URL from a provider-compatible exact endpoint
THE SYSTEM SHALL replace the endpoint path with `models`
AND SHALL treat the standard `chat/completions` suffix as one endpoint path
AND SHALL skip discovery when the configured URL has no path segment to replace

WHEN a model-list endpoint returns models
THE SYSTEM SHALL match listed IDs against each route's canonical model ID, the plan-translated request spelling, and protocol-prefixed aliases of either
AND SHALL strip one leading `models/` segment from a listed ID before comparing

WHEN a plan's listing matches none of that plan's routes for a protocol
THE SYSTEM SHALL treat the listing as unhelpful for that protocol and advertise all of that plan's statically eligible routes for it
AND log warning about fallback

**Rationale:** Model listing is a validation aid, not a required deployment dependency. Some OpenAI-compatible listings name models as `models/<id>`.

---
### REQ-LLM-003b: Typed Model Effort Capability Registry

WHEN the model registry describes a model's reasoning-effort capability
THE SYSTEM SHALL classify that capability as exactly one of:
- known native support, where the provider exposes a native reasoning-effort control and Phoenix knows the provider's accepted native values
- unknown support, where Phoenix cannot prove whether a native reasoning-effort control exists or which values it accepts
- unsupported, where Phoenix knows the provider has no native reasoning-effort control

WHEN the capability is known native support
THE SYSTEM SHALL store the provider-native value mapping as part of the model specification
AND SHALL make invalid native values unrepresentable to provider translation

WHEN the capability is unknown support or unsupported
THE SYSTEM SHALL preserve the distinction between those two cases
AND SHALL NOT collapse both into a single "off" or "none" state

**Rationale:** Phoenix needs a first-class capability model so request translation, UI affordances, and conversation state can distinguish "native and known", "maybe but unknown", and "definitively absent" without parallel ad-hoc flags.

---


### REQ-LLM-004: Request Format

WHEN making LLM request
THE SYSTEM SHALL send:
- System prompt content
- Conversation message history
- Tool definitions
- Model-specific parameters

WHEN a model uses the Chat Completions backend
THE SYSTEM SHALL translate system, user, assistant, tool-call, tool-result, text, and image content to Chat Completions-compatible messages
AND SHALL preserve model-issued tool call IDs across normalization and subsequent tool-result history
AND SHALL log unsupported provider-specific content blocks before dropping them

WHEN request includes images
THE SYSTEM SHALL encode appropriately for provider
AND respect provider's image size limits

WHEN a built-in Google gateway model targets an endpoint other than Google's own and receives images in a tool result
THE SYSTEM SHALL preserve those images in the owning tool-role message
AND SHALL preserve the original call identity, error text, and image order
AND SHALL NOT infer multimodal tool-result support for other compatible routes

WHEN a built-in Google model targets Google's own Chat Completions endpoint and tool results contain images
THE SYSTEM SHALL send text-only tool-role messages that preserve call identity and error text
AND SHALL deliver the images, in order and labelled with their call identity, in one user message after the uninterrupted run of tool results

**Rationale:** Consistent request format enables the state machine to work with any provider.

---
### REQ-LLM-004a: Model-Native Reasoning Effort Omission

WHEN a request targets a model whose reasoning-effort capability is unknown support or unsupported
THE SYSTEM SHALL omit the provider-native reasoning-effort field from the translated provider request
AND SHALL NOT serialize a guessed placeholder, sentinel, or default-native value on that model's behalf

WHEN a request targets a model with known native support and the conversation has no explicit override
THE SYSTEM SHALL use the model's configured native reasoning-effort default

WHEN a request carries an explicit override that the selected model cannot represent natively
THE SYSTEM SHALL fail before provider I/O with an explicit capability mismatch rather than silently degrading to an unrelated native value

**Rationale:** A missing native field means "Phoenix is not asserting a native effort value for this model." Guessing one would create false compatibility and hide capability mismatches.

---

### REQ-LLM-004b: Per-Conversation Explicit Reasoning Effort Override

WHEN a user explicitly sets a reasoning-effort override for a conversation
THE SYSTEM SHALL persist that override as conversation state independent of the selected model's default
AND SHALL apply it to subsequent requests for that conversation until the override is reset

WHEN the user resets the override
THE SYSTEM SHALL return the conversation to model-native default behavior rather than preserving the previous explicit value implicitly

WHEN a conversation is resumed, retried, or continued through the same conversation state
THE SYSTEM SHALL preserve the explicit override exactly

**Rationale:** Reasoning effort is a conversation-level choice once the user sets it; retries and continuations must not drift back to whatever the registry default happens to be.

---

### REQ-LLM-004c: Atomic Model Switch and Override Reset

WHEN a user requests a conversation model or access-plan change
THE SYSTEM SHALL admit it only from Idle, Error, or RecoverableContinuationFailure
AND SHALL evaluate admission against the authoritative effective conversation state
AND SHALL reject the change in every other state without modifying configuration or queuing a deferred switch.

WHEN the selected model or access plan changes for a conversation
THE SYSTEM SHALL apply the new selected model, the new access plan, and any simultaneous explicit reasoning-effort reset or replacement as one atomic state transition
AND SHALL NOT permit an intermediate persisted state where the old override is paired with the new model unintentionally

WHEN a model switch would leave the conversation with an explicit override the target model cannot represent
THE SYSTEM SHALL require the switch operation to include either a compatible replacement override or an explicit reset to model-native behavior

**Rationale:** Model selection and reasoning-effort state co-determine request translation. Updating them separately creates transient invalid combinations that can leak into retries, persistence, or sub-agent spawn snapshots.

---

### REQ-LLM-004d: Subagent Non-Inheritance of Native Reasoning Effort

WHEN Phoenix spawns a subagent conversation from a parent conversation
THE SYSTEM SHALL copy only the parent's explicit reasoning-effort override when one exists
AND SHALL NOT copy the parent's resolved model-native reasoning-effort value as if it were an explicit child setting

WHEN the parent conversation is using only model-native default behavior
THE child conversation SHALL resolve its own model-native default from its selected model independently

**Rationale:** A native default belongs to the selected model, not to the parent conversation. Copying the resolved native value into a child would freeze a provider-specific default across model boundaries and make non-overrides look user-explicit.

---

### REQ-LLM-004g: Fast Request Speed

WHEN a conversation uses a model and provider route that advertise Fast request speed
THE SYSTEM SHALL allow the user to select Standard or Fast independently of model reasoning effort
AND SHALL disclose that Fast increases request speed and usage cost

WHEN Fast is selected
THE SYSTEM SHALL translate it to the supported route's native request-speed control
AND SHALL send every required feature header for that control
AND SHALL NOT silently retry the request at Standard speed after a provider failure

WHEN Standard is selected
THE SYSTEM SHALL omit provider-native Fast controls from the request

WHEN the selected model or provider route does not support Fast mode
THE SYSTEM SHALL NOT advertise Fast capability
AND SHALL reject an explicit attempt to enable Fast
AND SHALL reset an inherited conversation selection to Standard when switching to that route

WHEN Phoenix records usage for a turn
THE SYSTEM SHALL persist the effective Standard or Fast selection with that turn
AND SHALL use that immutable value for speed-dependent historical cost calculations

WHEN a successful provider response reports effective request speed
THE SYSTEM SHALL parse it as a closed provider-native value
AND SHALL reject a missing, unknown, or contradictory Fast response before usage persistence
AND SHALL retain requested effective speed as the sole historical pricing authority

WHEN Phoenix spawns a subagent conversation
THE child conversation SHALL start with Standard request speed independently of the parent's selection

WHEN a conversation continues into a successor conversation
THE successor SHALL preserve the parent's request-speed selection

**Rationale:** Fast is a paid request-routing choice, not a model or reasoning-effort alias. Provider routes encode it differently. Route-aware capability gating prevents Phoenix from claiming support where the native control is unavailable, while per-turn persistence keeps historical pricing independent from mutable conversation settings.

---

### REQ-LLM-004h: Codex Model Discovery and Route Identity

WHEN ChatGPT/Codex authentication has a configured connection and loaded credential with an identified account
THE SYSTEM SHALL advertise and route Phoenix-supported built-in Codex models independently of whether provider discovery lists their exact wire identifiers

WHEN Codex model discovery fails or omits a Phoenix-supported built-in model
THE SYSTEM SHALL treat that result as advisory
AND SHALL surface an honest provider model error if execution rejects the selected model
AND SHALL NOT substitute another model, account, authentication route, or billing route

WHEN provider discovery lists a model absent from both the built-in and operator-configured catalogs
THE SYSTEM SHALL NOT register or qualify that model

WHEN direct OpenAI API authentication is configured
THE SYSTEM SHALL determine direct model availability independently of the ChatGPT account catalog

WHEN a model supports different native reasoning-effort values across direct OpenAI and Codex account routes
THE SYSTEM SHALL publish and validate the reasoning-effort capability of the selected route
AND SHALL NOT send direct-only values through the Codex route

WHEN the active Codex credential changes while model discovery is in flight
THE SYSTEM SHALL NOT publish the discovered catalog with a different account's credential

**Rationale:** Phoenix's built-in catalog defines the exact models and protocols Phoenix supports, while provider listing can omit executable models and therefore cannot deny a supported route. Credential and account binding still protect route identity, and provider execution remains authoritative for actual account entitlement without fallback to another identity or billing path.

---

### REQ-LLM-004e: Provider Translation of Reasoning Effort

WHEN request translation targets a provider with known native reasoning-effort support
THE SYSTEM SHALL translate Phoenix's internal reasoning-effort selection to the provider's native field and native value vocabulary

WHEN request translation targets a provider without known native support
THE SYSTEM SHALL preserve the internal reasoning-effort selection in Phoenix state and observability surfaces without inventing a provider field

WHEN provider translation uses a provider-native reasoning-effort field
THE SYSTEM SHALL compose it with the rest of the provider request shape rather than replacing or bypassing the common request format

**Rationale:** Provider translation is where internal selection becomes wire shape. The common request model stays authoritative; providers only contribute native encoding.

---

### REQ-LLM-004f: Output Budget Resolution and Reservation

WHEN Phoenix prepares an ordinary or continuation agent-turn request for a model with a bounded output budget
THE SYSTEM SHALL resolve one output-token budget equal to the model's declared supported output maximum
AND SHALL recover input room through the context-management policy when that preferred budget does not fit
AND SHALL NOT silently reduce that budget to accommodate retained input
AND SHALL use that single resolved budget both as the value sent in the provider's output-limit field and as the output headroom the context planner reserves
AND SHALL NOT derive the budget from reasoning effort, a continuation-versus-normal distinction, or a Phoenix-internal fixed allowance

WHEN reporting context-window usage
THE SYSTEM SHALL distinguish consumed input context from reserved output budget rather than treating reserved output capacity as already-consumed input context

WHEN the input plus the preferred reserved output budget does not fit the context window
THE SYSTEM SHALL first trim or compact available input to recover room for the preferred output budget rather than silently shrinking the request to a tiny output budget
AND SHALL, when a fixed prompt plus the reserved output budget still cannot fit, surface the condition through the context-management policy rather than dispatching a request whose output budget exceeds the model or context limit

WHEN an official OpenAI Responses route serves GPT-6.2 Astra or GPT-6.3 Astra
THE SYSTEM SHALL budget at most 922,000 input tokens for ordinary generation and continuation planning, including handoff review and shortening
AND SHALL apply that input ceiling independently of any smaller output reservation

Bounded utility requests such as titles, search interpretation, and structured QA MAY declare a smaller output limit for their specific contract. They SHALL use that same explicit limit for their own request accounting and SHALL NOT change the ordinary or continuation agent-turn default.

WHEN fitting an ordinary request before dispatch
THE SYSTEM SHALL account for its system prompt, finalized retained tool declarations and restrictions, rendered history including nested images, matching provider-private replay, and output reservation
AND SHALL attempt permitted stale-tool-result clearing before reporting a planned-capacity failure
AND SHALL distinguish conservative local planning from authoritative provider token counts

The completed-response continuation threshold remains governed by `specs/bedrock/requirements.md` REQ-BED-019; reserved future output SHALL NOT lower that threshold or reject an otherwise acceptable completed response.

**Rationale:** The model's capability ceiling is the right default request budget; a smaller Phoenix-internal allowance tied to reasoning effort starved reasoning-heavy turns and produced output-exhaustion failures before any visible answer. One resolved value keeps the sent limit and the reserved headroom from diverging, while context fitting protects input rather than quietly collapsing the output budget.

---

### REQ-LLM-004i: Tool Availability and Provider Continuation

WHEN tool execution eligibility changes during a conversation
THE SYSTEM SHALL preserve historical calls, arguments, results, errors, and required provider references
AND SHALL retain the latest authentic declaration for each tool name independently of current execution eligibility
AND SHALL check current execution authority before dispatching every new invocation
AND SHALL require admission under the originating request's callable policy and dispatch only to a tool whose input schema equals its authentic originating declaration, allowing live changes only to revoke that admission
AND SHALL return one matching unavailable error result without execution when authority is absent

WHEN preparing a provider request
THE SYSTEM SHALL render the current conversation policy using only controls supported by the selected route and model
AND SHALL bind request preparation and dispatch to the same resolved provider service so a registry reload cannot retarget prepared private continuation
AND SHALL preserve required provider-private continuation through retry and restart
AND SHALL scope Codex continuation to its selected account identity, preserving it through same-account token refresh and retiring it before requests under another account
AND SHALL admit Codex routes only when their account identity is known
AND SHALL retain complete Responses tool-round output envelopes, including returned assistant phase, until exchange settlement
AND SHALL keep provider-specific controls and private data outside portable public messages

WHEN a first-party Responses request declares Coordinator Bash or watch listing
THE SYSTEM SHALL publish a strict-compatible object schema with closed operation variants nested under `request`
AND SHALL enforce the selected WorkScope and saved peer through the normal execution admission rules.

WHEN a provider switch settles or authoritatively abandons an exchange
THE SYSTEM SHALL atomically retire its native continuation context with the selected-model settings
AND SHALL preserve conversation tool policy and public history
AND SHALL establish current policy afresh when returning to a provider
AND SHALL NOT revive retired private data, native events, or transport continuation handles

WHEN explicit context management removes a native tool-change anchor
THE SYSTEM SHALL establish a fresh native tool prefix and current policy at a legal visible position
AND SHALL NOT relocate individual historical native events or rewrite active private replay owners

WHEN a historical tool reference lacks an authentic retained declaration
THE SYSTEM SHALL report the missing declaration and preserve the exchange for retry
AND SHALL NOT fabricate a schema from historical arguments or assume that uncaptured declarations can be recovered

---

### REQ-LLM-005: Response Handling

WHEN LLM responds
THE SYSTEM SHALL parse into common format containing:
- Text content blocks
- Tool use requests with IDs and parameters
- End-of-turn indicator
- Usage statistics (tokens, cost)

WHEN response indicates tool use
THE SYSTEM SHALL extract tool name, ID, and JSON input for each tool

WHEN a provider returns signed or encrypted private blocks that are required to continue an unsettled tool exchange
THE SYSTEM SHALL store those blocks in provider-private replay state outside public transcript content
AND SHALL bind every private response set to its durable public assistant-message identity
AND SHALL replay each block unchanged at its validated original ordinal
AND SHALL retain all required private response sets until the exchange settles or is authoritatively abandoned
AND SHALL reject missing, rewritten, malformed, unknown, unsigned, or incorrectly positioned replay state before provider I/O

WHEN a Chat Completions tool call carries a Google thought signature
THE SYSTEM SHALL retain the signature privately with its exact tool-call identity and owning assistant-message witness
AND SHALL restore it as `extra_content.google.thought_signature` only on that validated tool call
AND SHALL preserve it across streaming assembly, retry, and restart without adding it to tool arguments or public transcript content

WHEN the accepted response starts or extends private replay
THE SYSTEM SHALL persist replay mutation with the active execution-state transition before tool execution
AND SHALL apply replay mutation only after stale-generation and reducer admission checks

WHEN the exchange settles or is authoritatively abandoned
THE SYSTEM SHALL clear private replay with the terminal message, state, settings, or handoff transaction that establishes settlement
AND SHALL NOT recreate a cleared response identity from a stale outcome

WHEN Phoenix serializes public messages, reconnect state, transcript APIs, search data, exports, errors, diagnostics, or logs
THE SYSTEM SHALL NOT include readable thinking, signatures, encrypted redacted data, or malformed raw provider payloads

WHEN Phoenix rebuilds a supported Anthropic request prefix that no longer matches preserved-thinking binding
THE SYSTEM SHALL request provider-side block dropping instead of freezing Phoenix's prompt prefix
AND SHALL record only bounded content-free transformation diagnostics

WHEN a Chat Completions response contains private reasoning content alongside final content
THE SYSTEM SHALL omit private reasoning from user-visible normalized content
AND SHALL preserve final text and tool calls

WHEN a Chat Completions response reports cached prompt tokens
THE SYSTEM SHALL split cached tokens from uncached input tokens without double counting

WHEN a Chat Completions response reports total prompt-and-generation token usage
THE SYSTEM SHALL include separately reported reasoning in normalized output usage exactly once
AND SHALL reject totals smaller than the reported prompt plus completion counts

**Rationale:** Normalized responses enable provider-agnostic state machine logic.

---

### REQ-LLM-006: Error Classification

WHEN LLM request fails
THE SYSTEM SHALL classify error into an explicit, named category
AND SHALL NOT use a catch-all or unknown classification

WHEN error is retryable under the generic automatic runtime policy (network timeout, transient rate-limit throttle, server error)
THE SYSTEM SHALL include retry-after hint when available
AND SHALL use 3 total attempts with nominal waits of 2 seconds and 4 seconds
AND SHALL NOT automatically retry a silent stall (`specs/llm-retry-visibility/requirements.md` REQ-LRV-009)

WHEN error is retryable under the selected-model overload policy
THE SYSTEM SHALL classify it separately from the generic automatic runtime policy

WHEN error is not retryable for automatic runtime retry but may be recovered by user action (authentication failure, usage-limit window reset)
THE SYSTEM SHALL classify automatic retry policy separately from user-resume policy
AND SHALL NOT use automatic retry classification to hide a persisted conversation resume affordance

WHEN error is a quota/usage-limit exhaustion (distinct from a transient throttle)
THE SYSTEM SHALL classify it as a non-auto-retryable error category distinct from the transient rate-limit category
AND SHALL classify it as user-resumable, because the quota window resets on a clock boundary and the user can resume the conversation once it clears

WHEN error indicates the selected model is at capacity (e.g. provider returns `server_is_overloaded`, `slow_down`, or `overloaded_error`)
THE SYSTEM SHALL classify it as `ServerOverloaded`, distinct from quota exhaustion, authentication failure, prompt rejection, invalid request, and generic server error
AND SHALL apply the dedicated selected-model overload retry policy in REQ-LLM-006b

WHEN the provider rejects the assembled prompt under its prompt policy (for example Responses API code `invalid_prompt`)
THE SYSTEM SHALL classify it as a prompt-rejection category distinct from a malformed request
AND SHALL NOT automatically replay the identical rejected request
AND SHALL classify the persisted error as user-resumable so a revised message or explicit continuation can recover within the same conversation

WHEN a provider returns a successful transport response whose terminal reason is refusal
THE SYSTEM SHALL discard any partial generated content from that response
AND SHALL classify the outcome as prompt rejection
AND SHALL NOT treat it as a tool-use continuation or an automatically retryable server failure

WHEN a streaming attempt fails, is refused, retries, or is cancelled after visible token deltas
THE SYSTEM SHALL clear only that attempt's ephemeral client buffer
AND SHALL NOT let a stale error or retry event clear a newer request's buffer

WHEN a request fails with an invalid-request classification
THE SYSTEM SHALL stop automatic retries of that request
AND SHALL allow the user to retry or dismiss the error within the same conversation
AND SHALL preserve the conversation identity and persisted transcript through that recovery
AND SHALL apply this user-resume policy to persisted invalid-request errors without requiring an error-text match or a server restart

WHEN a network error occurs on an access plan whose connectivity probe reports the plan unreachable
THE SYSTEM SHALL classify it as `connectivity_unavailable`, which is not retried automatically and is user-resumable (REQ-LLM-019)

WHEN a new error condition is encountered
THE SYSTEM SHALL require an explicit classification decision before it can be handled

**Rationale:** Error classification enables the state machine to select the appropriate automatic retry policy. Exhaustive classification prevents unknown errors from silently inheriting retry behavior. Quota exhaustion, model capacity, authentication failure, prompt rejection, and malformed requests require distinct recovery behavior. Automatic retry safety is also separate from user-triggered resume after external action or revised input.

---

### REQ-LLM-006a: Plan-Aware Quota Messages (Codex Backend)

WHEN a request through the codex backend (`chatgpt.com/backend-api/codex`) fails with HTTP 429 and a body indicating quota exhaustion
THE SYSTEM SHALL parse the structured error payload to extract:
- the user's plan type (e.g. plus, pro, team, business, enterprise, free)
- the quota reset timestamp when present
- the primary and secondary rate-limit window snapshots from response headers (used percent, window minutes, reset-at)
- the credits snapshot (has-credits, unlimited, balance) when present
- the active limit identifier and limit name when present
- the optional promotional message from the response headers

WHEN rendering a quota-exhaustion error to the user
THE SYSTEM SHALL produce a plan-aware message that names the recovery action appropriate to the user's plan (upgrade path for consumer plans, admin-contact for workspace plans, credit purchase for paid plans with depleted credits)
AND SHALL include the absolute reset time formatted in the user's local timezone when known

WHEN a 429 response from the codex backend does NOT indicate quota exhaustion (i.e. it is a transient per-window throttle)
THE SYSTEM SHALL classify it as the retryable transient rate-limit category, not as quota exhaustion

WHEN a request through any backend that is NOT the codex backend returns 429
THE SYSTEM SHALL apply the provider's existing generic error path
AND SHALL NOT attempt to parse codex-specific structured fields

**Rationale:** Phoenix's codex bridge routes ChatGPT-plan-backed traffic to a backend that returns structured quota state in both the response body (plan type, reset timestamp) and headers (window snapshots, credits, promo messages). Surfacing this structure as opaque text strands the user — they cannot tell whether to wait, upgrade, or contact an admin. The codex CLI (the canonical client for the same backend) already renders these strings; adopting the same wording avoids divergence with what users see in adjacent tools.

---

### REQ-LLM-006b: Bounded Selected-Model Overload Retry

WHEN an ordinary turn or continuation-summary request first receives `ServerOverloaded`
THE SYSTEM SHALL retain the selected model and retry that same logical request against that same model
AND SHALL NOT change models, purchase capacity, or open a second retry loop
AND SHALL set an absolute overload deadline 120 seconds after the first overload observation

WHEN scheduling selected-model overload retries
THE SYSTEM SHALL permit at most 5 total provider attempts
AND SHALL use nominal waits of 4, 8, 16, and 32 seconds before attempts 2 through 5
AND SHALL apply deterministic jitter in the inclusive range of minus 25 percent through plus 25 percent
AND SHALL derive that jitter from the stable logical request identity and target attempt so restart computes the same wait

WHEN a valid provider `Retry-After` hint is present and does not exceed 30 seconds
THE SYSTEM SHALL use the hint as a floor for the jittered wait

WHEN a valid provider `Retry-After` hint exceeds 30 seconds
THE SYSTEM SHALL stop automatic retry visibly
AND SHALL NOT truncate the hint to 30 seconds

WHEN a computed retry time reaches or exceeds the absolute overload deadline
THE SYSTEM SHALL stop automatic retry visibly
AND SHALL NOT renew the deadline

WHEN overload retry is waiting or in flight
THE SYSTEM SHALL persist the logical target, target attempt, retry time when waiting, first-overload time, and absolute deadline as conversation state

WHEN the runtime restarts with persisted overload retry state before its deadline
THE SYSTEM SHALL rearm a future retry once, dispatch a due retry once, or redispatch an in-flight target once according to the persisted phase
AND SHALL preserve the original target attempt and deadline

WHEN the runtime restarts at or after the persisted deadline
THE SYSTEM SHALL expire the overload retry without provider dispatch

WHEN selected-model overload retry stops because of attempt exhaustion, an over-limit provider hint, or deadline exhaustion
THE SYSTEM SHALL enter ordinary terminal `Error` for an ordinary turn
AND SHALL enter `RecoverableContinuationFailure` for continuation-summary generation while retaining the continuation operation identity and inputs

WHEN a user cancels an overload retry or Close settles the active conversation
THE SYSTEM SHALL retire both retry-timer authority and provider-admission authority
AND SHALL reject stale timer and provider outcomes

WHEN automatic continuation opens a successor request
THE SYSTEM SHALL use the request's single overload loop
AND SHALL NOT create another overload loop at the continuation-opening boundary

**Rationale:** Selected-model capacity is transient enough to merit bounded same-model retry, but it must not silently change the user's routing choice or outlive its accepted logical operation. Stable jitter prevents synchronized retries without making restart renew the wait. Persisted phase and absolute time bounds make process recovery deterministic, while target-specific terminal states preserve continuation identity.

---

### REQ-LLM-006c: Output-Token Exhaustion Classification

WHEN a provider response terminates because the model reached the request's output-token budget (Chat Completions `finish_reason` length, Responses `incomplete` with reason `max_output_tokens`, or Anthropic `stop_reason` max_tokens)
THE SYSTEM SHALL classify the outcome as a dedicated output-token-exhaustion category distinct from context-window exhaustion and from the malformed-response category
AND SHALL NOT automatically retry the identical request, because repeating unchanged parameters does not correct the budget limit
AND SHALL classify the persisted error as user-resumable so a revised message or revised settings that free output room can recover within the same conversation

WHEN an output-token-exhausted response carries a partial or truncated tool call
THE SYSTEM SHALL discard that tool call and SHALL NOT dispatch it

WHEN visible content was already streamed to the user before the output budget was reached
THE SYSTEM SHALL preserve that already-visible content under the existing streaming-buffer policy
AND SHALL NOT persist the truncated turn as a completed assistant turn

WHEN the input plus reserved output cannot fit the context window
THE SYSTEM SHALL classify that condition as context-window exhaustion rather than output-token exhaustion

The native Codex transport keeps its existing output-limit field handling and official terminal reasons unchanged; a provider response whose shape is malformed rather than budget-limited remains in the malformed-response category with its existing retry behavior.

This classification reuses the existing persisted request-outcome value for token-budget exhaustion; it introduces no new persisted outcome value and therefore requires no outcome-schema migration. Missing failed-attempt usage SHALL NOT be interpreted as zero billing; extending failed-attempt usage capture is outside this contract.

**Rationale:** An output budget stop is a well-formed provider response, not a transport fault, so retrying the identical request only wastes attempts and private reasoning. Users recover by freeing output room, so the error is terminal for automatic retry but resumable by the user. Keeping it separate from context-window exhaustion preserves distinct recovery guidance, and never dispatching a truncated tool call prevents a partial, structurally invalid call from executing.

---

### REQ-LLM-007: Usage Tracking

WHEN LLM response includes token counts
THE SYSTEM SHALL record input tokens, output tokens, and cache statistics

WHEN tracking context window usage
THE SYSTEM SHALL compute total as input + output + cache tokens

WHEN a model's token price depends on per-request context thresholds or route details that historical usage does not preserve
THE SYSTEM SHALL report its historical cost as unknown
AND SHALL NOT estimate cost from an incomplete aggregate pricing model

**Rationale:** Users need visibility into token consumption for context window management.

---
### REQ-LLM-007a: Reasoning Token and Effort Observability

WHEN Phoenix records usage or request telemetry for a response
THE SYSTEM SHALL record the effective reasoning-effort selection used for that request
AND SHALL record provider-reported reasoning-token usage when the provider exposes it

WHEN the provider does not expose reasoning-token usage
THE SYSTEM SHALL preserve the distinction between "not reported" and zero rather than fabricating a zero-valued reasoning-token count

WHEN a response is surfaced to users or operators through observability interfaces
THE SYSTEM SHALL make reasoning-effort and reasoning-token facts available without requiring access to raw provider payloads

**Rationale:** Reasoning effort is a user-visible control only if Phoenix can later explain what effective setting ran and, when available, how much provider-reported reasoning budget it consumed.

---

### REQ-LLM-008: Request Observability

WHEN an LLM request executes
THE SYSTEM SHALL emit bounded structured telemetry containing model, provider, transport, duration, token counts, retry attempt, a request identifier, conversation identifiers when conversation context exists, and classified failure reason when applicable
AND SHALL keep human-readable log filtering independent from exported trace filtering

WHEN the system measures provider time to first token (TTFT)
THE SYSTEM SHALL measure from the request transmission or dispatch boundary on the selected transport to the first provider event that carries generated model output
AND SHALL count generated text deltas, reasoning deltas, tool-call deltas, and other generated structured-output deltas as generation-bearing events
AND SHALL NOT count acknowledgements, pings, keepalives, metadata-only events, usage-only events, or terminal events as TTFT-bearing events

WHEN the system records or aggregates TTFT
THE SYSTEM SHALL preserve provider, model, and transport as first-class dimensions
AND SHALL support aggregate analysis by those dimensions

WHEN traces are exported
THE SYSTEM SHALL export only explicitly designated Phoenix spans
AND SHALL NOT export tracing events, dependency diagnostics, prompts, conversation content, tool schemas or arguments, authorization credentials or headers, raw provider payloads, WebSocket frames, SSE deltas, or parser buffers
AND SHALL enforce finite span attribute, event, and link limits before export

WHEN provider streaming diagnostics are logged locally
THE SYSTEM SHALL log only content-free structural metadata such as event type, byte count, parser counters, transport transition, classified error code, and timing milestones

WHEN request observability is persisted, exported, or surfaced for aggregate analysis
THE SYSTEM SHALL keep TTFT telemetry content-free and privacy-preserving
AND SHALL NOT include prompts, generated content, tool arguments, or any raw provider event payload needed only to reconstruct user-visible content

**Rationale:** Operators need request latency, TTFT, usage, correlation, retry, failure, and transport visibility without turning long-lived LLM spans into unbounded payload stores or exposing user content and credentials. Provider-centric TTFT must reflect provider generation onset rather than client-visible wording so that queueing, scheduling, prefill, and transport behavior remain comparable across providers and transports.

---
### REQ-LLM-008a: Reasoning Effort in Request Observability

WHEN an LLM request executes
THE SYSTEM SHALL include the effective reasoning-effort selection, the model capability classification that justified its wire encoding or omission, and any reserved output headroom in bounded structured telemetry

WHEN the selected provider request omits a native reasoning-effort field because support is unknown or unsupported
THE SYSTEM SHALL make that omission observable as an intentional classified outcome rather than leaving it implicit in missing provider payload fields

**Rationale:** Operators need to tell the difference between "effort omitted because unsupported", "effort omitted because unknown", and "effort sent natively" without inspecting raw request bodies.

---

### REQ-LLM-009: Streaming Responses

WHEN LLM provider supports streaming
THE SYSTEM SHALL deliver partial text content as it arrives from the provider
AND accumulate tool input fragments internally until complete
AND assemble a final structured response identical to the non-streaming path

WHEN provider does not support streaming
THE SYSTEM SHALL fall back to the non-streaming request path

WHEN streaming connection is interrupted mid-response
THE SYSTEM SHALL treat it as a retryable network error

WHEN a Chat Completions streaming request is sent
THE SYSTEM SHALL request a terminal usage chunk
AND SHALL accumulate text, tool-call fragments, finish reason, and usage into the final normalized response

WHEN a Chat Completions stream returns an inline error payload
THE SYSTEM SHALL classify and surface that error
AND SHALL NOT normalize it as an empty successful response

WHEN a Chat Completions stream ends without a terminal finish reason or completion sentinel
THE SYSTEM SHALL reject the incomplete stream as an invalid response

**Rationale:** Token-by-token streaming enables progressive display of LLM output (REQ-BED-025). The provider layer must deliver partial content while still producing the same final response type for the state machine.

#### REQ-LLM-009a: Responses Terminal Classification

WHEN a Responses transport receives an authenticated `response.completed` terminal event whose complete nonempty output consists only of structurally completed assistant messages containing no public content and structurally valid, non-incomplete reasoning items
AND every reasoning item, when present, has a positive reasoning-token subset of the billed output tokens
AND no reasoning tokens are reported when reasoning items are absent
AND the stream did not previously expose non-empty visible output or a function call in stream events
THEN Phoenix SHALL settle the request as a valid quiet end turn without fabricating visible assistant text.

WHEN any stream event exposes non-empty visible output or a function call
THEN Phoenix SHALL retain that evidence through terminal assembly and SHALL NOT settle quietly if a later event overwrites or omits the output item.

WHEN reasoning-token usage is present but is not a nonnegative in-range integer
THEN Phoenix SHALL classify the result as a retryable provider failure rather than treating the malformed value as absent or zero.

WHEN a Responses terminal includes reasoning items but does not report a positive reasoning-token subset of billed output
THEN Phoenix SHALL classify the result as a retryable provider failure rather than treating it as an unbilled empty turn.

WHEN billed output has no terminal model-visible content and the terminal shape does not prove a structurally valid quiet terminal
THEN Phoenix SHALL classify the result as a retryable provider failure rather than silently persisting an empty agent turn.

WHEN an HTTP/SSE Responses stream ends before a terminal event
THEN Phoenix SHALL classify the attempt as an interrupted retryable network failure and SHALL NOT fabricate completed status from partial output.

The HTTP/SSE and WebSocket transports SHALL apply the same terminal normalization to equivalent authenticated terminal events.

**Rationale:** Reasoning is authentic private provider output, not public transcript text. A completed reasoning-only turn is legitimate when usage and terminal shape prove it, while missing terminal content and pre-terminal EOF remain evidence of transport/provider loss.

#### REQ-LLM-009b: Gemini Thought Summaries Keep Long Streams Active

WHEN Phoenix streams a request using the Gemini gateway Chat Completions profile
THE SYSTEM SHALL request provider thought summaries through `extra_body.google.thinking_config.include_thoughts`
AND SHALL encode an explicit reasoning-effort override as that configuration's `thinking_level` (`LOW`, `MEDIUM`, or `HIGH`), omitting the level for the model's native default
AND SHALL NOT also send the top-level `reasoning_effort` field

WHEN that request carries an explicit reasoning-effort override with no Gemini thinking-level equivalent
THE SYSTEM SHALL reject the request before provider I/O
AND SHALL NOT drop or substitute the override

WHEN a Chat Completions stream delta is marked `extra_content.google.thought = true`
THE SYSTEM SHALL count the delta as provider and reasoning progress in stream telemetry
AND SHALL NOT deliver its text as streamed output, include it in normalized content, persist it, or replay it in a later request

WHEN a Chat Completions stream delta carries a message-level Google `thought_signature`
THE SYSTEM SHALL log and drop it
AND SHALL continue to retain and replay tool-call thought signatures as REQ-LLM-005 requires

WHEN a Gemini request is non-streaming or targets Google's own endpoint
THE SYSTEM SHALL send an explicit override as top-level `reasoning_effort` only when the route supports it, omit that field for the model's native default, and not request thought summaries

**Rationale:** With top-level `reasoning_effort`, Gemini sends no stream bytes while it thinks, so proxies and gateways close idle connections on long turns. Thought summaries arrive every few seconds and keep the connection active. Gemini rejects requests that set both controls. REQ-LLM-005 keeps readable thinking out of public content, so summaries serve only as progress. Google's own endpoint keeps `reasoning_effort` so an unmarked summary can never be treated as answer text; ADR-369 records why. A buffered response gains nothing from interim progress. Summaries do not renew the absolute attempt deadline (REQ-LLM-011).

---

### REQ-LLM-010: Native Codex Authentication

WHEN the Codex bridge authenticates with ChatGPT
THE SYSTEM SHALL use only the credential created by Phoenix's native Codex login flow
AND SHALL NOT read or modify Codex CLI authentication state

WHEN the user signs out of Codex in Phoenix
THE SYSTEM SHALL invalidate the same credential that owns Codex model access and quota status

WHEN the Codex backend rejects an access token for authentication during model inference
THE SYSTEM SHALL invalidate the rejected token so the next request on that account can refresh it
AND SHALL keep any newer token and any other account's credentials eligible for use.

**Rationale:** A single credential owner keeps model availability, quota identity, account switching, and sign-out behavior consistent.

---

### REQ-LLM-011: Provider Attempts Have an Absolute Total Deadline

WHEN Phoenix dispatches an LLM provider attempt
THE SYSTEM SHALL capture one absolute total deadline that bounds credential resolution, connection establishment, transport sends and reads, provider activity, transport recovery, fallback, body consumption, and response normalization for that attempt
AND SHALL measure the deadline on a monotonic clock that includes host suspend
AND SHALL check for expiration before processing further provider activity after resume
AND SHALL NOT renew the deadline because of provider events, non-visible generation, keepalives, reconnects, authentication retry, or fallback

WHEN a local connect, frame, or request timeout applies
THE SYSTEM MAY fail that operation earlier
BUT SHALL NOT treat a sequence of local timeouts as a substitute for the total deadline

WHEN the total deadline elapses before a complete response wins
THE SYSTEM SHALL cancel the process-local provider work
AND SHALL classify the attempt as `timed_out` distinctly from network failure and user cancellation
AND SHALL preserve content-free partial stream telemetry with `completed = false`
AND SHALL route the typed outcome through the current-generation retry or durable terminal-settlement path

WHEN a timed-out attempt is retried
THE SYSTEM SHALL retain the accepted durable turn and canonical user-message identity
AND SHALL allocate a distinct provider request identity
AND SHALL prevent a late result from an expired generation from persisting response content, executing tools, or altering terminal state

WHEN the finite retry budget is exhausted
THE SYSTEM SHALL durably persist the timeout failure and release conversation ownership through the direct-turn atomic terminal-settlement boundary

### REQ-LLM-012: LLM Attempt Outcomes Are Total and Idempotent

WHEN an LLM attempt reaches Phoenix's typed result boundary
THE SYSTEM SHALL finalize exactly one request-metric outcome as success, a provider failure class, `timed_out`, or `cancelled`

WHEN timeout, cancellation, success, or a late result races with another terminal classification
THE SYSTEM SHALL preserve the first terminal classification
AND SHALL make repeated persistence of the same request-and-retry identity idempotent

### REQ-LLM-013: Timeout Outcome Schema Migration Preserves Existing Metrics

WHEN a database without the `timed_out` LLM request outcome is upgraded
THE SYSTEM SHALL migrate the outcome constraint transactionally
AND SHALL preserve every existing metric row and outcome value unchanged
AND SHALL admit `timed_out`
AND SHALL continue rejecting undeclared outcome values

The migration is forward-only internal persistence under the project compatibility policy. It does not establish downgrade compatibility or a stable cross-version SQLite schema contract.

---

### REQ-LLM-014: Canonical Model Identity Is Distinct From Request Addressing

THE SYSTEM SHALL treat a model's Phoenix ID as the sole canonical identity for the picker, persistence, continuation, agent/worker selection, and every capability or transport check

THE SYSTEM SHALL represent the wire spelling used to address a provider request as a separate typed value, scoped to serialization, discovery-name matching, and replay/continuation binding only

AND SHALL NOT accept that typed request-addressing value anywhere a feature, capability, or transport check reads canonical model identity

AND SHALL NOT introduce a third identity field that duplicates either the canonical ID or the request-addressing value

WHEN a configured model declares a wire model name
THE SYSTEM SHALL preserve that configured name as the model's default request spelling
AND SHALL NOT mutate the model's canonical spec to apply a deployment-specific request-addressing override

WHEN resolving the request spelling for an outbound call
THE SYSTEM SHALL first resolve the conversation's pinned route `(model, access plan)`
AND SHALL then resolve the request spelling through that plan's name translation (REQ-LLM-015)
AND SHALL use the catalog spelling, ignoring every request-addressing override, when the plan's auth is `codex_oauth`

WHEN, in legacy mode only (REQ-LLM-003d), an operator configures `PHOENIX_LLM_REQUEST_MODELS` as an inline JSON map of backend route to Phoenix model ID to request spelling
THE SYSTEM SHALL accept only the three backend-route keys corresponding to Anthropic, OpenAI Responses, and OpenAI Chat Completions
AND SHALL reject the Codex bridge as a route key
AND SHALL reject an unknown route, an unknown model ID, a model ID whose backend does not match its route key, a blank request spelling, duplicate route or model keys, and malformed JSON
AND SHALL validate the entire map atomically before any entry takes effect, so a single invalid entry discards the whole configured map rather than applying a partial one

WHEN a request-addressing override changes which spelling is sent on the wire
THE SYSTEM SHALL change the derived continuation/route key accordingly
AND SHALL NOT change the model's canonical ID, capability classification, or the continuation/route key produced in the absence of an override

THE SYSTEM SHALL NOT automatically inject a `provider` request header inferred from model or route identity
AND SHALL continue to honor explicitly configured custom headers and the headers required for native Codex account binding and protocol framing

WHEN normalizing an OpenAI Responses API reply, whether delivered as a single JSON body or reassembled from a stream
THE SYSTEM SHALL bind the normalized response's model field to the request spelling that was sent
AND SHALL NOT bind it to the physical model name the provider reports in its reply, which may legitimately differ from the request spelling under a gateway or alias

WHEN matching a model against provider-reported model-list discovery
THE SYSTEM SHALL match using the model's resolved request spelling for its actual route, plus its canonical ID and normative backend-prefixed legacy aliases
AND SHALL continue to treat the Codex advisory catalog as non-binding: absence from it SHALL NOT deregister a supported built-in, and presence in it SHALL NOT register a model absent from the built-in or operator-configured catalog

**Rationale:** Conflating canonical identity with wire spelling forced every capability and transport check to special-case gateway-rewritten model names, and made an automatically inferred `provider` header silently wrong whenever a deployment's request spelling didn't match its actual provider. Splitting the two lets the picker, persistence, and capability checks stay keyed on a value that never changes under a gateway, while the wire spelling can be remapped per deployment through one validated, atomic configuration surface that native Codex — which owns its own account-bound addressing — is structurally excluded from.

### REQ-LLM-015: Access Plans

WHEN the user file declares `[access.<name>]` tables
THE SYSTEM SHALL treat each table as one access plan: one authenticated, billable route with its own auth, endpoints, headers, request tags, request-name translation, model filters, output caps, optional model listing, and optional `connectivity_probe` (REQ-LLM-019)
AND SHALL require plan names to match `^[a-z][a-z0-9_-]{0,63}$` and reserve `mock`
AND SHALL reject unknown fields everywhere and offer no field that can hold a secret value

THE SYSTEM SHALL support exactly three auth kinds:
- `codex_oauth`, the native Codex credential (REQ-LLM-010), allowed on at most one plan, serving only built-in OpenAI Responses models through the Codex backend, and rejecting `endpoints`, `models_url`, `names`, and `request_tags`
- `env`, reading a key from a named environment variable at process start; a missing or blank variable makes the plan unavailable with a status naming the variable, without failing startup
- `helper`, running a credential helper command with the `api_key_helper` contract and a positive TTL defaulting to 7,200,000 ms; plans with identical command and TTL share one helper instance

WHEN a plan's auth declares `header`
THE SYSTEM SHALL send the protocol-native key header for `api_key` (the default) and `Authorization: Bearer` on every protocol for `bearer`

WHEN an `env` or `helper` plan is declared
THE SYSTEM SHALL require at least one exact endpoint, keyed by `anthropic`, `openai_responses`, or `openai_chat_completions`, used as-is with no path appended (REQ-LLM-002)
AND SHALL NOT imply any provider URL the plan does not declare
AND SHALL let the plan serve a catalog model only when it declares an endpoint for that model's protocol

WHEN a plan declares an official provider endpoint
THE SYSTEM SHALL treat requests on it exactly as direct provider access
AND SHALL classify any URL that parses to the canonical OpenAI Responses endpoint as official Responses access

THE SYSTEM SHALL send a plan's `headers` and `request_tags` only on that plan's requests and listing calls
AND SHALL reject blank header or tag keys, headers the plan's auth sets (`authorization`, `x-api-key`, case-insensitive), and `request_tags` on a plan with any official provider endpoint

WHEN resolving a route's request spelling
THE SYSTEM SHALL use the catalog spelling for a `codex_oauth` plan
AND otherwise SHALL use the plan's `names.overrides` entry for the model when present
AND otherwise SHALL strip the plan's `strip_prefix` from the catalog spelling when present, then add its `add_prefix` unless already present, each either global or keyed by protocol
AND SHALL reject an override for an unknown model, for a model whose protocol the plan has no endpoint for, or with a blank value

THE SYSTEM SHALL admit a catalog model on a plan when it matches `include` (default: every model whose protocol has an endpoint on the plan) and does not match `exclude`, where `*` matches any run of characters
AND SHALL reject an exact pattern naming an unknown model and warn on a wildcard that matches nothing

WHEN a plan declares `max_output_caps`
THE SYSTEM SHALL require each cap to be positive and no larger than the catalog maximum
AND SHALL use the smaller of the catalog maximum and the cap as that route's output limit without changing the catalog spec

WHEN a declared plan's route resolves a continuation route key
THE SYSTEM SHALL append `:access=<plan>` to the key
AND SHALL NOT append it for a synthesized legacy plan

THE SYSTEM SHALL keep every retry, overload retry, quota failure, and auth failure on the pinned plan
AND SHALL NOT fail over to another plan automatically

**Rationale:** A plan is the unit a user pays for and authenticates against, so headers, tags, helpers, and name rules scope to it rather than to a protocol. Explicit endpoints make every plan say where its traffic goes. A plan-qualified route key retires provider-private replay whenever the account changes, while synthesized plans keep their keys so upgrading does not discard live replay.

---

### REQ-LLM-016: Routing Policy

WHEN several access plans serve one model
THE SYSTEM SHALL order them by `[routing].models` for that model, then `[routing].families` for its catalog family, then `[routing].default`
AND SHALL place plans absent from an override list after it in `default` order, and plans absent from `default` after the listed ones in name order
AND SHALL reject unknown plan names, families, or model IDs and duplicate entries

THE SYSTEM SHALL define a model's default route as the first plan in its order that advertises the model (REQ-LLM-017)

WHEN `[routing].default_model` is set
THE SYSTEM SHALL use it as the product default model in declared mode
AND SHALL let a non-empty `DEFAULT_MODEL` override it

**Rationale:** One ordered list covers the common case; per-family and per-model lists cover a gateway that serves one vendor better or a model that should prefer a cheaper account.

---

### REQ-LLM-017: Plan Model Listing

WHEN an access plan has a model-listing URL (`models_url`, or for a synthesized legacy plan the URL derived under REQ-LLM-003a)
THE SYSTEM SHALL keep that plan's listing state in memory as not configured, pending, listed with IDs and fetch time, or failed with an error, its time, and the last good listing if any

THE SYSTEM SHALL refresh listings in one background task that fetches each listing plan immediately, retries a pending plan every 5 seconds, otherwise checks every 60 seconds, retrying a failed listing and refetching a listing older than 15 minutes, and bounds each fetch by a 10 second timeout
AND SHALL use only an already-cached helper credential and SHALL NOT start or wait for an interactive helper
AND SHALL NOT delay startup or route registration for a listing

THE SYSTEM SHALL advertise a statically eligible route when its plan has no listing, its listing is pending, its listing failed with no earlier success, the listing matches the route (REQ-LLM-003a), or the listing matches none of the plan's routes for that protocol
AND SHALL keep using the last good listing after a later failure

THE SYSTEM SHALL use advertising to decide what the model picker, the model list, the spawn schema, and new selections (create, upgrade, spawn) offer and accept
AND SHALL NOT use advertising to block execution of an already-pinned route

WHEN the plan's auth is `codex_oauth`
THE SYSTEM SHALL keep the Codex catalog advisory under REQ-LLM-004h and SHALL NOT filter by it

**Rationale:** Listings catch typos and retired models without becoming a startup dependency; a pinned conversation keeps running and lets the provider answer honestly if the model is gone.

---

### REQ-LLM-018: Conversation Model and Access-Plan Target

THE SYSTEM SHALL persist for every conversation the access plan it targets together with its model

WHEN a conversation is created
THE SYSTEM SHALL pin it to the explicitly requested plan, validated against advertised routes, or otherwise to the model's default route
AND SHALL reject an unknown or unadvertised plan with an error listing the plans that serve the model
AND SHALL pin a sub-agent with no explicit route to its parent's exact model and plan
AND SHALL pin a continuation successor to its predecessor's plan in the same transaction that creates it

WHEN a conversation whose row predates plan persistence is first built into a runtime
THE SYSTEM SHALL pin it with a conditional write, only if still unpinned, to its continuation predecessor's plan when it has one, and otherwise to the first plan in routing order with a registered route for the model, whether or not a listing advertises it
AND SHALL use that plan on every later build, including after a restart during a turn

WHEN a conversation's pinned plan no longer serves its model
THE SYSTEM SHALL fail the turn with an error naming the model, the pinned plan, and the plans that serve the model
AND SHALL NOT reroute the conversation

THE SYSTEM SHALL keep a conversation's plan fixed within a turn
AND SHALL change it only through an admitted model switch (REQ-LLM-004c, REQ-LLM-004l)

WHEN a model switch omits the access plan
THE SYSTEM SHALL keep the current plan when the model is unchanged and take the target model's default route when the model changes
AND SHALL revalidate reasoning effort and Fast against the target route

THE SYSTEM SHALL record the plan on each turn's usage and each LLM request metric

WHERE the web client displays model settings
THE SYSTEM SHALL identify the selected access plan and distinguish the routing default from other plans.

WHEN a web conversation reports a resumable authentication error on a pinned access plan
THE SYSTEM SHALL identify that plan and offer its sign-in flow when one is available
AND SHALL label any offered plan switch with its destination and require the user to choose it explicitly.

WHEN a sign-in flow offered by that error completes successfully (a credential helper run completes, Codex sign-in succeeds, or a Codex reset is redeemed)
THE SYSTEM SHALL resume the conversation once, exactly as the error's Retry would
AND SHALL NOT resume when the user has sent a message, dismissed the error, retried, or switched plans since the error appeared
AND SHALL NOT resume when the user closes the sign-in flow or the sign-in fails.

**Rationale:** Persisting the plan makes a conversation's account stable across restarts and configuration edits. Failing honestly instead of rerouting avoids billing an account the user did not choose. Resuming after a successful sign-in saves a second click, while the guards keep a late sign-in from replaying a request the user has already moved past.

---

### REQ-LLM-019: Access Plan Connectivity Probe

WHEN an access plan declares `[access.<name>.connectivity_probe]`
THE SYSTEM SHALL accept exactly one of three kinds, each rejecting unknown fields:
- `http` with `url` (http or https, with a host, and no `user:password@`) and optional `expect_status`, a non-empty list of distinct status codes from 100 to 599
- `tcp` with `address` as `host:port` or `[ipv6]:port`, with no scheme, path or spaces, a non-blank host, and a port from 1 to 65535
- `command` with a non-blank shell command
AND SHALL accept an optional `timeout_ms` from 100 to 10,000, defaulting to 3,000
AND SHALL accept an optional non-blank `message` of at most 500 characters
AND SHALL allow a probe on every auth kind
AND SHALL name the full field path (for example `access.gateway.connectivity_probe.url`) in every validation error

WHERE an access plan declares no probe, or the plan is synthesized from legacy settings
THE SYSTEM SHALL run no connectivity check for it and SHALL classify its errors without one

THE SYSTEM SHALL run a plan's check only:
- after a request on that plan fails with a network error
- after that plan's credential helper run fails
- when explicitly requested through the re-check endpoint
AND SHALL NOT run a check at startup or before a request

WHEN running a check
THE SYSTEM SHALL send no credential, plan header, or request tag
AND SHALL treat an `http` check as reachable when any response arrives, or a listed status when `expect_status` is set, without following redirects or reading the body
AND SHALL treat a `tcp` check as reachable when a connection to any resolved address is established, trying every resolved address at once
AND SHALL treat a `command` check as reachable when the command exits 0, with no stdin, and without capturing its output
AND SHALL bound every check by its timeout, kill a timed-out command, and treat a timeout as unreachable
AND SHALL name the probe in logs and messages only by `scheme://host[:port]`, `host:port`, or the word `command`, never by URL path, query, or command text

WHEN several checks of one probe overlap
THE SYSTEM SHALL run the probe once and share its outcome
AND SHALL let a failure-triggered check reuse an outcome less than 5 seconds old
AND SHALL NOT let an explicitly requested check reuse a finished outcome
AND SHALL let plans with identical probe configuration share one probe

WHEN a request fails with a network error and the plan's check reports it unreachable
THE SYSTEM SHALL classify the failure as `connectivity_unavailable` instead of a network error
AND SHALL use the probe's `message`, or a default naming the plan, followed by a line naming the probe target and failure reason
AND SHALL NOT retry it automatically
AND SHALL classify it as user-resumable
AND SHALL keep the network classification and its automatic retries when the check reports the plan reachable

WHEN a plan's credential helper run fails during credential recovery and the plan's check reports it unreachable
THE SYSTEM SHALL end recovery with a `connectivity_unavailable` error carrying the same message (REQ-CREDHELPER-010)

WHEN a client calls `POST /api/access-plans/{plan}/connectivity-check`
THE SYSTEM SHALL run a fresh check, joining one in flight, and return `{"status": "reachable"}`, `{"status": "unreachable", "message": …}`, or `{"status": "not_configured"}`
AND SHALL return 404 for an unknown plan

THE SYSTEM SHALL NOT report probe outcomes in the model list

WHERE the web client shows a user-resumable `connectivity_unavailable` conversation error (not a failed continuation summary, which keeps its own retry) on a pinned access plan
THE SYSTEM SHALL name the plan, show the server's message, and offer "Check connection & retry", Retry, Dismiss, and any same-model plan switch
AND SHALL resume the conversation when the user's check reports the plan reachable and otherwise show the failed check time inline
AND SHALL discard a user's check result when the user retried, dismissed, switched plans, or sent a message while it ran
AND SHALL report a reachable plan without sending a second retry when this error already sent one
AND SHALL check again every 5 seconds without overlapping checks, for at most 10 minutes
AND SHALL stop checking when the error is replaced, the user retries, dismisses, switches plans, or sends a message, a check reports `not_configured`, or a check resumes the conversation

WHEN a background check reports the plan reachable
THE SYSTEM SHALL resume the conversation at once if the window has focus
AND otherwise SHALL show that the connection is restored and resume on the window's next focus
AND SHALL apply the REQ-LLM-018 resume guards to every resume

**Rationale:** A plan reached through a private network fails as an opaque network or authentication error when that network is down. A probe the user declares turns that failure into a named, actionable cause without adding latency to healthy requests, because it runs only after something already failed. Retrying automatically cannot fix a disconnected network, so the error waits for the user; the focus gate keeps several open windows from each resuming the same conversation.

---


### REQ-LLM-004j: One Capacity Decision for the Prepared Request

WHEN preparing an ordinary or tool-free continuation request
THE SYSTEM SHALL resolve effective context capacity from the selected model and route
AND SHALL freeze the complete input, tool declarations and restrictions, applicable private replay, generation settings, output reservation, and project-guidance snapshot before the capacity decision
AND SHALL dispatch that same prepared request or discard its plan if any frozen input changes
AND SHALL keep live execution authority and revocation checks authoritative at dispatch.

THE SYSTEM SHALL distinguish ready, reducible input pressure, and irreducible capacity conflict as exhaustive planning outcomes
AND SHALL distinguish locally planned pressure from an authoritative provider context rejection
AND SHALL count cached input as occupying context.

WHEN preferred output plus input does not fit
THE SYSTEM SHALL attempt permitted worthwhile stale-result clearing, then route an eligible parent to durable compaction if retained history can be reduced
AND SHALL expose a recoverable capacity conflict when mandatory input and preferred output cannot fit
AND SHALL NOT retry the unchanged impossible plan or create a successor with an error notice as its handoff.

Ordinary and continuation requests SHALL share capacity accounting, but MAY assemble different input under their retention contracts. Compaction SHALL NOT recursively compact itself. A sub-agent SHALL use its existing bounded terminal failure contract rather than create a parent continuation.

### REQ-LLM-004k: Counting Evidence and Bounded Fallback

WHEN determining input occupancy
THE SYSTEM SHALL distinguish provider-counted, verified local-tokenizer, and conservatively estimated counts
AND SHALL bind a count to the exact prepared request and selected route
AND SHALL NOT treat model aliases, a shared API protocol, or public text tokenization alone as proof of complete request accounting.

WHEN local planning indicates that input may exceed capacity, or would otherwise reduce or reject input, and the configured route explicitly supports input counting
THE SYSTEM SHALL attempt at most one remote count across all candidates in one logical request-planning operation, including its clearing and handoff planning, with a finite absolute timeout and no counting retry
AND SHALL use a supported count as planning evidence with any provider-documented uncertainty
AND SHALL preserve that evidence across planning passes for the same frozen input
AND SHALL fall back to local planning on unavailable, failed, or timed-out counting without changing model, route, or credentials.

THE SYSTEM SHALL compare predicted occupancy with actual provider usage only for the same dispatched prepared request
AND SHALL preserve unknown usage as unknown
AND SHALL NOT depend on remote counting availability, automatic tokenizer downloads, endpoint capability probing, or a durable counting workflow.

### REQ-LLM-004l: Model and Route Changes Preserve Work

WHEN a selected model or access plan changes
THE SYSTEM SHALL admit the change only under REQ-LLM-004c and apply the accepted selection to subsequent requests
AND SHALL NOT change an in-flight request or introduce a queued model-switch lifecycle
AND SHALL replan against the new effective limits and output maximum whenever the model or the access plan changed
AND SHALL preserve portable public history, tool-call/result pairing, user corrections, and unresolved work
AND SHALL retain provider-private replay and transport continuation state only when the destination route's existing compatibility contract permits it
AND SHALL NOT silently select another model to avoid a capacity conflict.

A switch SHALL use the same clearing, compaction, and conflict policy as other input pressure. A supported switch SHALL NOT require cache reuse or a shared tokenizer between routes.

### REQ-LLM-004m: Predictable Prefix Changes

WHEN input sources, retained history, model, route, and relevant settings are unchanged
THE SYSTEM SHALL produce identical provider-visible historical input and declaration ordering
AND SHALL append new activity without re-rendering old observations into new mutable summaries.

THE SYSTEM SHALL refresh ordinary repository guidance and skill metadata at a new user-turn boundary and retain that snapshot throughout the turn's tool loop
AND SHALL keep authoritative permission changes live regardless of snapshot stability.

WHEN clearing, compaction, instruction refresh, model/route changes, or tool-policy changes require a prefix change
THE SYSTEM SHALL preserve correct semantics even when cache reuse is lost
AND SHALL identify the deliberate change in request diagnostics
AND SHALL NOT promise provider cache residency, hit rate, or cross-model reuse.

For Codex-auth, direct API, and compatible gateway routes, cache controls SHALL be selected from that route's verified capabilities rather than inferred from protocol name alone.

### REQ-LLM-004n: Route-Qualified Tool Discovery

WHEN a request has tools eligible for deferred discovery
THE SYSTEM SHALL select a discovery mode from the resolved model, provider route, and installed tool surface
AND SHALL distinguish eager loading, native Anthropic search, OpenAI hosted search, OpenAI client-executed search, and local function-based search
AND SHALL use eager loading when the selected surface cannot execute the required search mechanism rather than hide tools behind an unavailable search.

WHEN an OpenAI direct API or qualified Responses-compatible route supports hosted tool search
THE SYSTEM SHALL declare native `tool_search` with deferred eligible function definitions
AND SHALL preserve hosted search output in the accepted exchange's private Responses envelopes
AND SHALL NOT execute hosted search as a local function.

WHEN a Codex bridge route uses native client-executed tool search
THE SYSTEM SHALL execute the lookup through the shared local discovery engine
AND SHALL return typed selected schemas in native `tool_search_output` at their discovery position
AND SHALL NOT insert newly discovered deferred schemas into the leading Codex declaration prefix.

WHEN a qualified Codex native client search arrives as `tool_search_call` or the exact namespaced function `tool_search.tool_search_tool`
THE SYSTEM SHALL project it to the same executable discovery operation and native-client receipt
AND SHALL retain its original private envelope during the active exchange
AND SHALL reconstruct settled native discovery using canonical native call/result items
AND SHALL NOT infer native discovery from an ordinary function name or an unqualified route.

WHEN a compatible Chat Completions route uses local discovery
THE SYSTEM SHALL expose an eager ordinary `tool_search` function and withhold undiscovered deferred schemas
AND SHALL add authenticated selected schemas to subsequent request declarations
AND SHALL keep the public search result a compact names-only summary rather than duplicate full schemas in public tool text.

WHEN local or native client-executed search runs
THE SYSTEM SHALL validate and bound its query and result count
AND SHALL deterministically search the permitted catalog frozen for its originating provider request
AND SHALL NOT use a mutable process-local index or arbitrary public result JSON as catalog or execution authority.

WHEN an owned tool round accepts a search result
THE SYSTEM SHALL atomically persist its protocol identity and selected schema rows with the canonical tool-result message and execution state
AND SHALL validate successful selections against the originating query, frozen catalog, and derived public summary
AND SHALL retain a parent record for empty or failed results so their function or native-client protocol remains distinguishable
AND SHALL preserve immutable selections across duplicate adoption, retry, and restart.

WHEN preparing or executing a discovered tool
THE SYSTEM SHALL keep full permission policy separate from the actual advertised-name snapshot
AND SHALL require the originating request's permission, advertisement, and authentic schema as well as current execution authority
AND SHALL revoke stale selections when their tool is removed, disabled, or has a different schema
AND SHALL preserve authentic historical call/result pairing without inventing missing declarations.

WHEN native Codex client search restores history from another discovery mode
THE SYSTEM SHALL admit deferred tools only from current-schema native-client loading records
AND SHALL NOT promote ordinary function-search records or historical-only deferred names into native-loaded execution authority
AND SHALL preserve the ordinary records' original function-call protocol while allowing a new native search to load those tools.

WHEN local function discovery prepares a request
THE SYSTEM MAY reuse authentic selections from either stored protocol and authentic historical declarations
PROVIDED THAT the schemas are physically advertised and still satisfy current policy and schema validation.

WHEN estimating or counting a discovery-enabled request
THE SYSTEM SHALL account for schemas at their actual provider-visible placement
AND SHALL NOT count a hidden local catalog as if every schema were advertised.

**Rationale:** Large tool catalogs should consume model context only as needed, while discovery preserves provider-native caching, durable conversation evidence, and independent execution permissions.

### REQ-LLM-004o: Deferred Tools Stay Discoverable

WHEN a request's discovery mode withholds deferred tools from the model's view (native Anthropic search, OpenAI client-executed search, or local search)
AND the request may call at least one deferred tool
THE SYSTEM SHALL name those deferred tools in the request's system prompt, in a stable order that depends only on the tool surface, with a bounded name count
AND SHALL say that they load through tool search.
AND SHALL include the list in every projection that prices that request, such as successor-capacity review.

WHEN the discovery mode is eager, or is hosted OpenAI search that already declares each deferred tool's name and description
THE SYSTEM SHALL NOT add the list.

Rationale: a deferred tool whose existence the model cannot see is effectively removed. On Codex client-search routes, `ask_user_question` calls per request fell about 85% after it became deferred without such a list.
