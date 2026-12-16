# Named Coordinators — Executive Summary

## Status

Proposed; integration and end-to-end verification pending. No live service, credentials or real scheduling data were used.

| Requirement | Proposed verification |
| --- | --- |
| REQ-NCO-001/002 | Upgrade a file-backed fixture with existing Ember history, home, Authority and a pending delivery. Race name provisioning, restart with and without config, verify binding reuse and Ember-only delivery. |
| REQ-NCO-003/004 | Use an authenticated disposable server, deterministic model and mock MCP transport. Verify denied native and unlisted tools at discovery and dispatch, separate head moves, blocked recovery when disabled, preserved instructions and generated-only openings after restart, and explicit Ember reads without automatic ingestion. |
| REQ-API-036/037 | Exercise opt-in/authentication failures, literal-only sends, exact direct and steering retries, continuation races, pending openings and bounded original history. |
| REQ-CEXT-009 | Verify no tool before activation or connection, same-file explicit allowlist, and no cross-identity or ordinary-pool fallback, including for retained selections. |

## Synthetic workflow

1. Add the following to `/etc/phoenix-ide/coordinators.toml` on an instance with owner authentication. Restart Phoenix to provision the name.

   ```toml
   version = 1

   [coordinators.helper]
   enabled = true
   instructions = "Use only the approved mock tool; save proposals, never book meetings."
   ```

2. Resolve `GET /api/coordinators/helper` over verified TLS with the owner Bearer credential. Add the returned `product_conversation_id` to the same trusted `coordinator-extensions.toml` file as the mock server definition. For example:

   ```toml
   [extensions."11111111-1111-4111-8111-111111111111"]
   mcp_servers = ["mock-schedule"]
   mcp_tools = { mock-schedule = ["save_proposal"] }
   ```

   Restart a second time to load the activation, then wait for the matching MCP connection. Name lookup alone does not confirm tool readiness.

3. Follow [REQ-API-031](../api/requirements.md#req-api-031-explicit-public-literal-chat) for the exact receiver and literal smoke check. Send `POST /api/conversations/22222222-2222-4222-8222-222222222222/chat` if that row is the resolved writable head:

   ```json
   {
     "text": "Find one eligible synthetic 1:1 and save a proposal. Do not book it. Report the proposal ID.",
     "message_id": "33333333-3333-4333-8333-333333333333",
     "expansion_policy": "literal_text"
   }
   ```

4. Keep the returned `history_url` (`/api/coordinators/by-id/11111111-1111-4111-8111-111111111111/history` in this example), and follow `before` while `has_older` with `message_limit=30`. Use `@transcript:22222222-2222-4222-8222-222222222222#message-<persisted-message-id>` to cite the exact mock result, e.g. `{"proposal_id":"mock-001"}`. Resolve the name again for the next intent; retry an uncertain prior send only on its exact original transcript, using its original UUID and payload.
