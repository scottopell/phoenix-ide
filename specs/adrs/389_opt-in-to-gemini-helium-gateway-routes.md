# ADR-389: Opt in to Gemini Helium gateway routes by exact request name

- **Status:** Accepted
- **Date:** 2026-12-18
- **Affects:** REQ-LLM-003e, REQ-LLM-004e, REQ-LLM-009b, REQ-LLM-014, REQ-LLM-017

## Context

Google documents `gemini-helium` and five Chat Completions effort values on
its Gemini Developer API. Its separate Vertex AI endpoint does not document
that same five-value contract for Helium. Datadog AI Gateway listings identify
model IDs available to a caller, but no Helium alias was confirmed. A listing
also cannot establish whether the Chat route retains the thinking controls,
marked thought summaries, tool signatures, or tool-result images.

## Options considered

- Use the older Gemini registration rule and guess a gateway name. This can
  advertise models the account cannot use or an endpoint cannot serve correctly.
- Support only the Developer API. This avoids that assumption but excludes
  gateways that already preserve the Gemini Chat contract.
- Support the Developer API and require explicit gateway opt-in. This allows
  compatible gateways without making a name or compatibility claim for them.

## Decision

Choose explicit opt-in. Match the built-in Helium ID and endpoint, not the wire
alias. Use the documented Developer API endpoint and spelling there, with all
five explicit `reasoning_effort` values and no thought summaries. Elsewhere,
require an exact per-model name override and a gateway that implements the
existing Gemini Chat profiles. Use ADR-369 for streaming and `reasoning_effort`
for buffered requests; publish only the three levels supported by both
profiles. Unset effort leaves the native `HIGH` in effect without an explicit
level. Neither the separate Vertex AI endpoint nor a native-only or lossy
translation route is supported by this decision.

## Consequences

The picker and exact worker selection share one Phoenix ID, even if the
configured request name differs by account. Ordinary plan and listing filters
still apply. Operators must confirm the account's exact request name and Chat
contract before opting in; Phoenix does not infer either or fall back to the
native Google transports.

## References

- [Google Gemini Developer API model](https://aistudio.google.com/docs/models/gemini-helium) and [OpenAI compatibility](https://aistudio.google.com/docs/openai#thinking)
- [Vertex AI OpenAI compatibility](https://docs.cloud.google.com/gemini/platform/models/start/openai)
- [Datadog AI Gateway request contract](https://docs.datadoghq.com/ai_gateway/requests/)
- [ADR-369](369_stream-gemini-thought-summaries-as-progress-only.md) and [LLM requirements](../llm/requirements.md)
