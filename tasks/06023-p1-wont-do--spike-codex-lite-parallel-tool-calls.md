Spike: find out whether the Codex Lite route accepts parallel tool calls. Outcome is open: enabling them, or confirming `false` is working as intended (upstream `openai/codex` also sends false), are both valid results.

Codex Responses-Lite requests hardcode `parallel_tool_calls: false`, so gpt-6-astra (Ember's model) and the other Lite-route models can never batch tool calls.

Prod evidence (prod.db, Ember Coordinator Jul 16 - Nov 29 2026): 28.8k tool-calling round trips, 99.95% of them carry exactly one call. Median context per Coordinator round trip is ~134k tokens (4.64B total, 70 h of LLM time), so every serialized lookup re-reads the whole context. 13k round trips sit in runs of 3+ consecutive read-only calls (query_database, resolve_reference, read_conversation...).

Where it is pinned:
- `crates/phoenix-llm/src/openai.rs` `CodexResponsesLiteRequest::from_platform` sets `parallel_tool_calls: false`
- `specs/llm/responses.allium` rule `CodexResponsesLitePrefixTranslated` ensures `parallel_tool_calls: false` (introduced in #481, "Align Codex caching and add WebSocket continuation")

Prior work: task 08500 (#1125, `556752545`) already executes independent calls from one native response as a concurrent batch (cap eight), but deliberately kept the Lite flag false to match upstream `openai/codex` at `44de9d99`, based on a source audit only, with no live probe. So the runtime side exists; the gap is the wire flag plus live evidence. Risk: upstream Codex sending false may mean the bridge ignores or rejects true.

The user expects astra-6 through the bridge to support parallel tool calls. Not yet verified live: Codex quota was exhausted when this was filed.

Spike is done when one of these outcomes is reached:
1. A live probe on the Codex route (gpt-6-astra, websocket and http_sse) with `parallel_tool_calls: true` is accepted and returns >1 function_call in one response when prompted for independent lookups; WebSocket continuation and prompt caching still work (check cache_read_tokens).
2. The spec rule and the Lite request set `parallel_tool_calls: true` (or per-model if some Lite models reject it), with tests updated and an ADR recording the reversal.
3. A live Coordinator (Ember) turn shows >1 call in one round trip executed through the 08500 batch path, with results paired in source order. Re-run the prod measurement (share of Coordinator round trips with >1 tool_use) after deploy.
4. If the provider rejects `true`, record that evidence in the ADR and close as wont-do; code-mode becomes the batching path instead.

## Outcome (2026-12-03): wont-do, outcome 4

Live probe through Phoenix's own `LlmService` path: every Codex Responses Lite create with `parallel_tool_calls: true` is rejected with HTTP 400 `X-OpenAI-Internal-Codex-Responses-Lite requires parallel_tool_calls to be false.` This holds on WebSocket and HTTP/SSE for gpt-6-astra, and on WebSocket for gpt-5.6-sol/luna/terra, gpt-6-sol/luna, gpt-6.1-sol/terra and gpt-6.2-astra/sol. With `false`, every model returns exactly one call per response, continuation stays incremental and follow-ups hit the prompt cache. Evidence and decision: `specs/adrs/354_codex-responses-lite-keeps-parallel-tool-calls-false.md`.

`false` is a provider requirement, so this is working as intended. Code mode (a read-only `run_script` tool for Ember) becomes the batching path. Separately, the probe found that with the Lite selector header omitted, the Codex route accepts `true` and astra emits all 9 independent calls in one response. That route is tracked as its own follow-up task, not adopted here.
