# Add Gemini Helium without assuming gateway availability

Add `google/gemini-helium` to the picker, named workers, and exact `spawn_agents` selections on eligible Chat Completions routes. Preserve existing models and default preferences. Helium can be a child under a qualified parent; as a parent, it remains limited to one active Work child.

- The [Gemini Developer API](https://aistudio.google.com/docs/openai#thinking) accepts `gemini-helium` and five explicit efforts: `minimal`, `low`, `medium`, `high`, and `xhigh`. The direct route does not request thought summaries. Unset effort leaves native `HIGH` in effect.
- A compatible gateway requires an exact per-model wire name. It must support `low`, `medium`, and `high` in both request modes and preserve marked stream progress, signed tool calls, and tool-result images. A listed name alone does not establish compatibility. The Vertex AI Chat endpoint and native-only or lossy gateway translations are not supported by this profile.
- The [model's shared context](https://docs.cloud.google.com/gemini/platform/models/gemini/helium.md) is 1,048,576 tokens across input, thinking, and output. Phoenix uses the single-segment ceiling of 65,536 output tokens and retains normal access-plan caps. No long decode, pricing, Fast mode, or hosted tool search is added.

[Configuration and prerequisites](../docs/agents-config.md#gemini-helium) · [ADR-389](../specs/adrs/389_opt-in-to-gemini-helium-gateway-routes.md) · [PR #1599](https://github.com/scottopell/phoenix-ide/pull/1599)

Synthetic tests cover route and effort discovery, buffered and streaming wire formats, thought privacy, signed tool and image replay, and exact worker selection and parent admission. No live model calls, Datadog account entitlement, or Helium alias verification is claimed. The Datadog prerequisite is an exact allowed ID from the account's model listing and a Chat route that preserves the documented wire behavior.
