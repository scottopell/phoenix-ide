# Named Coordinators — Executive Summary

## Status

Implemented and verified with disposable SQLite databases, a deterministic model, and a mock MCP server. No live scheduling service or real scheduling data was used.

| Requirement | Verification |
| --- | --- |
| REQ-NCO-001/002 | File-backed upgrade retains Ember’s identity, history, home, Authority and pending event. Independent DB handles converge on one named binding; head moves are separate and the pending event reaches only Ember. |
| REQ-NCO-003/004 | The mock workflow records one proposal. After continuation and restart, the successor retains its instructions and tool policy, accepts its reserved opening, and the same history URL still contains the original proposal. Disabled recovery does not start a named actor. |
| REQ-API-036/037 | Router and commit-boundary tests cover owner-only reads, literal input, stale and pending-opening refusals, and direct and steering retries at the original address. |
| REQ-CEXT-009 | The model sees the mock tool only for the granted identity. Attempts by Ember and ordinary work do not call it. Retained native selections and inactive named heads are refused. |
| REQ-CEXT-010 (named spelling) | Specified; no test run recorded. An operator-pinned native-user OAuth reference under `named_native_http_oauth` admits only its allowlisted tools to one provisioned, enabled named identity, with per-runtime selection scoping. Qualification is pending; see [Coordinator Extensions](../coordinator-extensions/executive.md) and ADR-386. |

**Trust boundary:** Names separate prompts, transcripts, background activity and model tool grants; they are not private storage. Ordinary Work and enrolled peer callers that already have read-only SQL access can read named application rows under the existing SQL restrictions. Disabling a name does not hide its stored history. Typed peer reads still reject named transcript and message references, and a named runtime gets no SQL tool.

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

### Read a proposal back

Example `200` from `GET /api/coordinators/by-id/11111111-1111-4111-8111-111111111111/history?message_limit=30` after the direct send above, before continuation (selected response fields):

```json
{
  "product_conversation_id": "11111111-1111-4111-8111-111111111111",
  "canonical_route": "/api/coordinators/by-id/11111111-1111-4111-8111-111111111111/history",
  "latest_transcript_row_id": "22222222-2222-4222-8222-222222222222",
  "writable_transcript_row_id": "22222222-2222-4222-8222-222222222222",
  "latest_opening": {"status": "none"},
  "segments": [{
    "segment_ordinal": 0,
    "transcript_row_id": "22222222-2222-4222-8222-222222222222",
    "messages": [
      {
        "message_id": "22222222-2222-4222-8222-222222222222:33333333-3333-4333-8333-333333333333",
        "conversation_id": "22222222-2222-4222-8222-222222222222",
        "sequence_id": 1,
        "message_type": "user",
        "origin": {"kind": "user_api"},
        "content": {"text": "Find one eligible synthetic 1:1 and save a proposal. Do not book it. Report the proposal ID."}
      },
      {
        "message_id": "44444444-4444-4444-8444-444444444444",
        "conversation_id": "22222222-2222-4222-8222-222222222222",
        "sequence_id": 3,
        "message_type": "tool",
        "content": {"tool_use_id": "fixture-call", "content": "{\"proposal_id\":\"mock-001\"}", "is_error": false}
      }
    ]
  }],
  "before": null,
  "has_older": false
}
```

After continuation the same URL shows the new latest transcript and the original segments. Follow the opaque history cursor if the old records are off-page. Use the returned `conversation_id` and `message_id` for citations. The mock proposal ID is a tool result, not derived from the chat UUID; Phoenix does not guarantee a one-to-one mapping from chat inputs to tool results. An owner can also submit an exact citation to `POST /api/global/resolve` as `{"reference":"@transcript:<id>#message-<persisted-message-id>"}` and follow the returned `href` for a one-message API read. A transcript-only citation links to the product history.

| Chat response | What the UUID identifies in this implementation |
| --- | --- |
| `{"queued":true}` | Accepted direct input. There may be no history row yet. When it materializes, its user message has `message_id = <original transcript>:<UUID>` on the original transcript. |
| `{"queued":true,"steering":true}` | Accepted steering, not a history row yet. When drained, the user message keeps the raw UUID. If still queued when continuation moves the queue, it can appear on the successor; read its actual `conversation_id` from history. A message already in history doesn't move. |
| `{"queued":true,"already_persisted":true}` | An exact retry found the materialized input. The response does not carry the history row ID, transcript ID, proposal ID or completion status. Use product history to find the row. |

**After a timeout or head move:** Retry the exact original transcript, UUID and intent, including `literal_text`. A durable receipt can still report pending admission, materialization or `409 turn_terminal` after the head moves. If the old row refuses a new admission as `409 stale_head`, don't send that UUID to the successor. A timeout or a missing row on a history page is not proof that the earlier attempt did not commit. `POST /api/conversations/<original transcript>/messages/reconcile` with `{"message_ids":["<UUID>"]}` reports `steering_queued` while steering is queued (including after it moves), or `persisted` with the actual transcript and message ID once direct or steering input materializes. It does not report a pending direct receipt or prove that an `absent` attempt was never accepted. If you cannot establish what happened, leave the outcome unknown rather than automatically issuing a new UUID. The generated opening on the successor is a separate input, not a replay of the original UUID.

**Version and side-effect limits:** `/api/version` is a client-side preflight, not a server-checked write precondition. `/chat` does not bind a request to the verified SHA or promise the receiver won't change between the check and admission. Admission or materialization does not prove the model finished, a proposal exists, or an MCP side effect ran exactly once.
