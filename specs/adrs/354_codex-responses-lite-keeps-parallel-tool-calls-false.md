# ADR-354: Codex Responses Lite keeps parallel tool calls false

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** Allium rule `CodexResponsesLitePrefixTranslated` (`specs/llm/responses.allium`)

## Context

Codex Responses Lite requests set `parallel_tool_calls: false`. The value was
chosen to match upstream `openai/codex`, based on a source audit only. The
runtime can already run several independent calls from one native response as
one concurrent batch. The Lite flag is the only thing that keeps the Codex
route from producing such responses.

Production data for Ember (the Global Coordinator, gpt-6-astra on the Codex
route, over WebSocket and HTTP/SSE) covers July 16 to November 29, 2026. It
has 28.8k tool-calling round trips, and 99.95% of them carry exactly one call.
The median context per round trip is about 134k tokens. Each serialized lookup
therefore re-reads the whole context. About 13k round trips sit in runs of
three or more consecutive read-only calls.

A live probe on 2026-12-03 sent real requests through Phoenix's own
`LlmService` path (`ModelRegistry`, Codex credentials, the
`CodexResponsesLiteRequest` translation). An environment override set the Lite
flag, and a second override skipped the WebSocket pool to force HTTP/SSE. The
prompt asked for nine independent lookups across three function tools and
asked for them to be issued in parallel. The probe ran three rounds per trial.

Results:

| Configuration | Models | Outcome |
|---|---|---|
| Lite, `parallel_tool_calls: true`, WebSocket | gpt-6-astra | HTTP 400 on the first create |
| Lite, `parallel_tool_calls: true`, HTTP/SSE | gpt-6-astra | HTTP 400 on the first create |
| Lite, `parallel_tool_calls: true`, WebSocket | gpt-5.6-sol, gpt-5.6-luna, gpt-5.6-terra, gpt-6-sol, gpt-6-luna, gpt-6.1-sol, gpt-6.1-terra, gpt-6.2-astra, gpt-6.2-sol | HTTP 400 on the first create, same message |
| Lite, `parallel_tool_calls: false`, WebSocket | all of the above | Accepted; exactly 1 call per response; follow-ups incremental (`previous_response_id`, about 520 bytes sent instead of about 24 KB); cache reads of 4864 to 5376 tokens on follow-ups |
| Lite, `parallel_tool_calls: false`, HTTP/SSE | gpt-6-astra | Accepted; exactly 1 call per response; cache reads varied between trials |
| Lite selector header omitted (platform-shaped request on the Codex route), `parallel_tool_calls: true`, HTTP/SSE | gpt-6-astra, gpt-6.2-astra | Accepted; all 9 calls in the first response; finished in 2 rounds instead of 9+; cache reads varied between trials (one 5120-token hit in 6 follow-up rounds) |

The 400 body for every Lite `true` request was:
`X-OpenAI-Internal-Codex-Responses-Lite requires parallel_tool_calls to be false.`

gpt-5.6 was not configured in the probe registry and was not tested.

## Options considered

1. **Set the Lite flag to `true` for some or all Lite models.** The provider
   rejects every such create with 400, on both transports and for every
   tested model. This is not available.
2. **Keep `false` on Lite.** This matches the provider's stated requirement and
   upstream `openai/codex`. Lite keeps WebSocket transport, incremental
   continuation and the stable tools-in-input prefix. Ember stays at one call
   per round trip.
3. **Route Ember's model off Lite to the platform-shaped Codex request so the
   model can batch.** The live probe shows the bridge accepts this today and
   the model batches all nine independent calls. The costs are large. Phoenix
   uses the Codex WebSocket transport only for Lite, so this loses incremental
   continuation. It also reverses the Lite translation chosen for these models
   and depends on a bridge shape that the upstream client does not send for
   them. Prompt-cache behavior on this shape was not characterized beyond a
   handful of trials.

## Decision

Keep `parallel_tool_calls: false` on Codex Responses Lite (option 2). `false` is
a provider requirement of the Lite selector, not a conservative default. Phoenix
cannot change it on that route. Batching for Ember goes through a different
path. One option is a read-only script tool ("code mode") that runs several
lookups in one tool call. Another is the off-Lite route in option 3, which is
recorded as a separate follow-up task and not adopted here.

## Consequences

- **Positive:** There is no code change and no regression risk. The source-only
  audit behind the original choice is now backed by direct provider evidence.
- **Negative:** Ember keeps paying one full-context round trip per lookup on
  the Codex route. The runtime's concurrent batch path stays unused there.
- **Neutral:** gpt-6-astra and gpt-6.2-astra can emit many calls in one
  response when the bridge allows it, so the model capability exists. The gate
  is the Lite selector. If the provider later lifts this requirement, revisit
  this ADR with a new probe instead of editing it.

## References

- `CodexResponsesLiteRequest::from_platform`, `supports_responses_lite`,
  `complete_streaming` (Codex WebSocket and HTTP/SSE dispatch) in
  `crates/phoenix-llm/src/openai.rs`.
- `specs/llm/responses.allium`, rule `CodexResponsesLitePrefixTranslated`.
- Concurrent execution of independent calls from one native response:
  `tasks/08500-p2-in-progress--parallel-tool-calls.md`.
