Codex Responses-Lite requests hardcode `parallel_tool_calls: false`, so gpt-6-astra (Ember's model) and the other Lite-route models can never batch tool calls.

Prod evidence (prod.db, Ember Coordinator Jul 16 - Nov 29 2026): 28.8k tool-calling round trips, 99.95% of them carry exactly one call. Median context per Coordinator round trip is ~134k tokens (4.64B total, 70 h of LLM time), so every serialized lookup re-reads the whole context. 13k round trips sit in runs of 3+ consecutive read-only calls (query_database, resolve_reference, read_conversation...).

Where it is pinned:
- `crates/phoenix-llm/src/openai.rs` `CodexResponsesLiteRequest::from_platform` sets `parallel_tool_calls: false`
- `specs/llm/responses.allium` rule `CodexResponsesLitePrefixTranslated` ensures `parallel_tool_calls: false` (introduced in #481, "Align Codex caching and add WebSocket continuation")

The user expects astra-6 through the bridge to support parallel tool calls. Not yet verified live: Codex quota was exhausted when this was filed.

Done when:
1. A live probe on the Codex route (gpt-6-astra, websocket and http_sse) with `parallel_tool_calls: true` is accepted and returns >1 function_call in one response when prompted for independent lookups; WebSocket continuation and prompt caching still work (check cache_read_tokens).
2. The spec rule and the Lite request set `parallel_tool_calls: true` (or per-model if some Lite models reject it), with tests updated and an ADR recording the reversal.
3. Phoenix runtime executes multiple calls from one response correctly for the Coordinator (tool results all returned, ordering preserved).
4. If the provider rejects `true`, record that evidence in the ADR and close as wont-do; code-mode becomes the batching path instead.
