# ADR-369: Stream Gemini thought summaries as progress only

- **Status:** Accepted
- **Date:** 2026-12-09
- **Affects:** REQ-LLM-004e, REQ-LLM-005, REQ-LLM-009, REQ-LLM-009b, REQ-LLM-011

## Context

Built-in Gemini models on a Chat Completions gateway receive Phoenix's effort
selection as top-level `reasoning_effort`. Measured live, a streaming request in
that shape gets no SSE bytes until Gemini finishes thinking. Proxies and
gateways with a 300-second idle cutoff then close long-thinking turns.

The same endpoint streams thought summaries every few seconds when the request
omits `reasoning_effort` and sends
`extra_body.google.thinking_config.include_thoughts: true`. It returns HTTP 400
when a request sets both controls, and `thinking_budget` is rejected on Gemini 4
models. A summary arrives in `delta.content` marked
`delta.extra_content.google.thought: true`. Answer text has no marker. A
message-level `thought_signature` can arrive on the final empty chunk.
Tool-call signatures keep their existing place.

Phoenix has no surface for readable provider thinking. `TokenChunk` carries only
answer text and quota snapshots. Anthropic thinking lives only in private
replay. The iOS client hides thinking blocks. REQ-LLM-005 keeps readable thinking
out of public messages, transcripts, search, and exports.

## Options considered

1. **Keep `reasoning_effort`.** No change, and long turns keep failing at
   intermediary idle cutoffs.
2. **Request thought summaries and use them only as progress.** Map explicit
   low/medium/high to `thinking_level`, and drop the summary text after counting
   it in telemetry. This fixes the cutoff without a new surface.
3. **Request summaries and show them live.** This needs a new token-chunk kind,
   an SSE wire event, web and iOS rendering, and a change to REQ-LLM-005's
   privacy rule. It would show Gemini thinking while Anthropic and Responses
   thinking stayed hidden.

## Decision

Choose option 2. On streaming requests for built-in Gemini models through a
configured endpoint other than Google's own, Phoenix sends the Google thinking
config instead of `reasoning_effort`. A typed request field allows exactly one of
the two controls. An explicit effort with no Gemini level fails before provider
I/O instead of being dropped. A marked delta counts as provider and reasoning
progress and never becomes streamed text, content, persisted state, or replay.
A message-level `thought_signature` is logged and dropped. Tool-call signatures
replay unchanged.

Non-streaming requests keep `reasoning_effort`: a buffered body gains nothing
from interim progress, and its thought shape is unverified. Google's own endpoint
also keeps `reasoning_effort`. Google's documentation describes the same request
config, but this direct route has not been probed. Older direct responses marked
thoughts inline in `content`, which this parser would treat as answer text.

Option 3 is a product feature for all providers, not a Gemini transport fix. It
stays a separate decision.

## Consequences

- **Positive:** long Gemini turns stay active through intermediaries with idle
  cutoffs. Stream telemetry shows reasoning progress before the first answer
  text.
- **Positive:** summary text is never stored, so it can't leak into transcripts
  or later requests.
- **Negative:** Gemini pays to generate summaries that nobody sees.
- **Negative:** the absolute attempt deadline (REQ-LLM-011) still bounds a turn.
  Summaries prevent idle disconnects, not deadline expiry.
- **Negative:** `ChatRoute::GeminiGateway` covers every non-Google endpoint
  configured for a built-in Gemini model. An endpoint that silently drops
  `extra_body` loses the effort selection, and one that rejects it fails every
  streaming Gemini turn. The route already assumes gateway behavior for tool
  signatures and tool-result images.
- **Neutral:** Google's own endpoint keeps the silent-thinking behavior until it
  is probed.
- **Neutral:** provider TTFT (REQ-LLM-008) stops at the first thought summary on
  these streams, so it drops even though answer text arrives no sooner.
  Time to first visible text still measures the answer.

## References

- ADR-276 (Gemini tool signatures through Chat Completions), ADR-301 (direct
  Google tool images).
- `streaming_chat_reasoning_control`, `ChatReasoningControl`,
  `GeminiThinkingLevel`, `ChatDeltaGoogleContent`, and
  `ChatStreamAccumulator::process_event` in `crates/phoenix-llm/src/openai.rs`.
- `specs/llm/requirements.md` REQ-LLM-009b; `specs/llm/chat-completions.allium`
  `GeminiThoughtSummariesAreProgressOnly`.
- Google Gemini OpenAI compatibility documentation (thinking configuration via
  `extra_body`).
