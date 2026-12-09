# Stream Gemini thought summaries on the Chat Completions route

## Problem

Built-in Gemini models on `openai_chat_completions` (`ChatRoute::GeminiGateway` /
`GeminiDirect`) send top-level `reasoning_effort`. Gemini then streams 0 SSE bytes
until thinking finishes, so long-thinking turns hit proxy/gateway 300s idle cutoffs.
Measured live (gateway): omitting `reasoning_effort` and sending
`extra_body.google.thinking_config.include_thoughts: true` streams thought summaries
every ~4-5s from ~3s. Both fields together → HTTP 400. Thoughts arrive in
`delta.content` tagged `delta.extra_content.google.thought: true`.

## Product decision needed: keepalive-only vs. visible thoughts

Phoenix has **no** live-thinking display path today:

- `TokenChunk` is only `Text` | `RateLimitSnapshot`; there is no thinking SSE event.
- Anthropic thinking lives only in private replay (`AnthropicPrivateBlock::Thinking`).
- iOS deliberately renders `thinking` blocks as `EmptyView()`; the web "thinking (N lines)"
  aside is the `think` *tool* card.
- `specs/llm/requirements.md` (private replay REQ) says public messages, reconnect
  state, transcript APIs, search, exports SHALL NOT include readable thinking.

So "surface Gemini thoughts in the Thinking block" means building a new feature
(new chunk variant, SSE wire event + codegen, web + iOS rendering, and amending that
REQ), and it would leave Anthropic/Responses thinking still invisible.

**This plan does keepalive-only (option A).** Thought chunks count as provider
progress and `GenerationKind::Reasoning` telemetry; their text is dropped with a
`debug` log, exactly like today's `reasoning_content`. That fixes the 300s
disconnect, needs no spec reversal, and makes "thought text leaks into `Text` or
replay" structurally impossible (it is never stored). Ephemeral live display for all
providers (option B) can be a follow-up task if wanted. **Reviewer: approve A, or say
so if you want B in this PR.**

## Plan

### 1. Request translation (`crates/phoenix-llm/src/openai.rs`)

- Add a typed `extra_body: Option<ChatExtraBody>` on `ChatCompletionsRequest` →
  `{ google: { thinking_config: { include_thoughts: true, thinking_level?: LOW|MEDIUM|HIGH } } }`.
- `GeminiThinkingLevel` enum (`Low|Medium|High`, serde `SCREAMING_SNAKE_CASE`) with a
  fallible conversion from `ModelEffort`. These are the only levels the Gemini
  registry entries expose. An explicit level outside that set returns
  `LlmError::invalid_request` instead of being silently dropped or swapped
  (REQ-LLM: never drop or substitute an explicit effort). Native default
  (`explicit_level() == None`) omits `thinking_level`.
- Make the choice once, as a typed enum (`ChatReasoningControl::{TopLevel(Option<ModelEffort>), GoogleThinking(..)}`),
  so the request struct can't hold both `reasoning_effort` and `extra_body`.
- Applies to the **streaming** path on Gemini routes only. Non-streaming
  `complete_chat` keeps `reasoning_effort`: a buffered body gets no keepalive
  benefit, and the non-streaming thought shape is unverified, so changing it risks
  leaking thoughts into visible text. `OpenAi` / `Compatible` routes stay unchanged.
- **Direct Google endpoint:** Google's OpenAI-compat docs show the same
  `extra_body.google.thinking_config` shape, but older direct responses wrapped
  thoughts in `<thought>` tags inside `content`, not the `thought: true` flag. I
  will probe `generativelanguage.googleapis.com` if a key exists on this host. If
  the response matches the gateway shape, enable it there. If it doesn't, or I
  can't probe, `GeminiDirect` keeps `reasoning_effort` and I file a follow-up
  task (a guessed shape could leak thoughts into answer text).

### 2. Streaming parse (`ChatStreamAccumulator`)

- Add `extra_content: Option<ChatDeltaExtraContent>` to `ChatDelta`. Its Google
  part has `thought: Option<bool>` and `thought_signature: Option<String>`. This
  type is deserialize-only and separate from the tool-call
  `ChatGoogleContent { thought_signature: String }`, which stays required. That
  keeps the outbound tool-call replay type unchanged: one type per wire site.
- `thought == Some(true)`: record reasoning generation telemetry and send no
  `TokenChunk`. Don't append to `content` or set `visible_kind`. Debug-log the
  dropped bytes. `record_provider_event_at` already runs for every event, so
  provider liveness and `provider_event_count` count these chunks.
- A message-level `thought_signature` (final-text chunk) is dropped with a debug
  log. Phoenix doesn't replay text signatures today, and Google enforces
  signatures only on function calls. Note for reviewer: no "final-text signature
  replay" invariant exists in code or spec to preserve. Tool-call signature
  handling (`ChatToolCallBuilder`, `ChatResponseSet.tool_signatures`,
  `validate_chat_replay`) stays as is.
- Thought-only stream with no answer and no tool call: keep the existing
  empty-response error path. The existing `reasoning_tokens` usage accounting
  stays.

### 3. Tests (unit, in `openai.rs` tests)

- Request JSON for all 5 Gemini models × {low, medium, high, native default} on
  gateway (and direct if enabled): `extra_body.google.thinking_config` is present
  and `reasoning_effort` is absent. Invalid explicit level → error.
  Non-streaming and `OpenAi`/`Compatible` keep `reasoning_effort`, with no
  `extra_body`.
- Stream fixtures using the measured shape: interleaved thought chunks, then
  answer text, then a final `content:""` chunk carrying `thought_signature`. Also
  thoughts followed by tool calls with signatures. Assert no `TokenChunk` for
  thoughts, final `Text` is the answer only, tool signatures are captured,
  telemetry counts reasoning and provider events, and a thought-only stream
  errors as empty.
- Replay round-trip: next-turn request `messages` contain no thought text, and
  tool-call `extra_content.google.thought_signature` is preserved.
- Extend the ignored `crates/phoenix-llm/tests/gemini_gateway.rs` with a streaming
  thought probe (first byte well before turn end, all effort levels, tool replay).
  Run it once live with in-memory credentials and record results in `executive.md`.

### 4. Specs

- `requirements.md`: add a REQ under Chat Completions reasoning. On streaming
  Gemini routes, request provider thought summaries through the provider
  thinking control instead of the effort field, never send both, treat thought
  chunks as progress, and keep them out of visible content and replay.
- `chat-completions.allium`: extend `ReasoningContractIsRouteSpecific` with the
  Gemini thought-flag rule.
- `executive.md`: add a dated section with the probe results. New ADR: Gemini uses
  `thinking_config` for liveness, plus the keepalive-only display decision.

### 5. Delivery

`./dev.py check` → PR to `scottopell/phoenix-ide` → hosted CI green on final head →
adversarial + Codex review with 0 actionable findings and 0 open threads. No
merge, deploy or release.

## Out of scope (note for follow-up)

- Live thinking display for any provider (option B).
- `complete_streaming_chat` builds its reqwest client with a 10-minute **total**
  `timeout`. Keepalive alone can't carry a Gemini turn past 10 minutes. I'll file
  a task to switch this to an idle/read timeout.

## Outcome notes

- Option A approved and implemented. Google's own endpoint was not probed (no
  direct key on the host), so `GeminiDirect` keeps `reasoning_effort`; follow-up
  in task 38010. Option B is task 38011 (brainstorming).
- The proposed follow-up for the 10-minute total timeout was dropped.
  REQ-LLM-011 requires one absolute attempt deadline that keepalives must not
  renew, so that bound is intentional. Thought summaries fix intermediary idle
  cutoffs only.
- Live gateway results are recorded in `specs/llm/executive.md`
  ("Gemini thought-summary streaming").
