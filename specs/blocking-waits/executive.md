# Blocking Waits — Executive

## Status

REQ-BW-001 is enforced by a build-time exhaustive classification and tests in `coordinator_wait_coverage` (every state classified; every named tool registered on the production Coordinator; this table names every state; Stop is never a Coordinator action). REQ-BW-002 to REQ-BW-004 are implemented for plan review and question answering locally and on saved peers. REQ-BW-005 has the gaps listed under Follow-ups.

Verified at source level only. A tool or peer route works on an instance only after it is built and deployed with this change; a peer built earlier reports `peer_lacks_capability`.

## Conversation states

"Entry" is how a Coordinator learns of the state: a local watch event, or a federated event on a `terminal_and_waits_v2` subscription (terminal facts only on `terminal_v1`). "Inspect" is how it reads detail. Actors: **auto** the runtime, **tool** the Coordinator through the named tool, **user** deliberately the user alone, **outside** something outside Phoenix.

| State | Entry (local / federated) | Inspect | Ways out |
|---|---|---|---|
| `idle` | Turn-ending watch events (completed, failed, cancelled) / terminal facts | `read_conversation` | tool `send_conversation_message` starts a turn |
| `llm_requesting` | none (in progress) | `read_conversation` | auto response or error; user Stop |
| `seeded_llm_requesting` | none (in progress) | `read_conversation` | auto response or error |
| `server_overload_retrying` | none (in progress) | `read_conversation` | auto retry or deadline error; user Stop |
| `tool_executing` | none (in progress) | `read_conversation` | auto tool completion, `propose_task`, `ask_user_question`; user Stop |
| `cancelling_tool` | none | `read_conversation` | auto, to idle |
| `awaiting_sub_agents` | none (in progress) | `read_conversation` | auto child results; user Stop |
| `cancelling_sub_agents` | none | `read_conversation` | auto, to idle |
| `error` | `failed` watch event with reason / failed terminal fact | `read_conversation`, `query_database` | tool `send_conversation_message` for user-resumable errors; user dismiss; outside fix for non-resumable errors |
| `awaiting_continuation` | none (in progress) | `read_conversation` | auto summary result or failure (not cancellable) |
| `recoverable_continuation_failure` | `failed` event "continuation summary failed" / failed terminal fact | `read_conversation` | user retry in the UI |
| `awaiting_recovery` | **none** (see Follow-ups) | `read_conversation`, `query_database` | auto when the credential returns or the helper fails; outside operator action; user Stop |
| `awaiting_task_approval` | `awaiting_task_approval` watch event / `task_approval_wait` event | tool `inspect_task_proposal` (local or peer) | tool `decide_task_proposal`: approve, reject, request changes; user, including compact-and-continue; user Stop rejects |
| `awaiting_user_response` | `awaiting_user_response` watch event (with questions) / `question_request` event | `read_conversation`; questions in the local event text | tool `answer_conversation_question` (local, or a peer that reported the question to this Coordinator); user answer or dismiss; plain messages are refused |
| `context_exhausted` | `failed` event "context exhausted" / failed terminal fact with continuation flag | `read_conversation` | tool `continue_conversation` (local or peer); auto when automatic continuation is on; user resolve |
| `handed_off` | none | `read_conversation` | none (read-only) |
| `terminal` | none | `read_conversation` | none (read-only) |
| `completed` | n/a (sub-agent only) | n/a | none |
| `failed` | n/a (sub-agent only) | n/a | none |
| `provisioning` | creation events / n/a | `create_conversation` status | auto provisioning; tool `create_conversation` retries the same request |
| `creation_failed` | creation failure event | `create_conversation` status | tool `create_conversation` with a new request |
| `creation_cancelled` | creation cancel event | `create_conversation` status | tool `create_conversation` with a new request |

Stop (`UserCancel`) is never a Coordinator action.

## Waits persisted outside the state

| Wait | Who resolves it |
|---|---|
| `coordinator_user_questions` (Coordinator asking the user) | user answers; Coordinator posts, withdraws and lists through `post_user_question`, `withdraw_user_question`, `list_user_questions` |
| `reminders` | auto at the due time |
| `automatic_continuation_admissions`, `continuation_dispatch_intents`, `approval_continuation_requests`, `approval_request_obligations` | auto; the Coordinator sets only the preference (`set_automatic_continuation`, local or peer) |
| `product_creation_jobs`, `conversation_creation_jobs` | auto; `create_conversation` status and retry |
| `sub_agent_batches` | auto |
| Goal controls | Coordinator through `prepare_goal` and `apply_goal` (local or peer) |
| Close | Coordinator re-runs `close_conversation`; it reports blockers and never forces |
| Slack gateway inboxes | outside (Slack) |
| Federation delivery and gap notices | auto; a gap is reported in the Coordinator's input |

## Follow-ups

- `awaiting_recovery` pushes no event to a watching Coordinator. It is visible only by reading the conversation. A new watch outcome and federated event are owed (task `34004`).
- `recoverable_continuation_failure` can be retried only in the UI. Whether a Coordinator may trigger that retry is a policy decision owed to the user.
- Plan reviews that predate occurrence capture stay inspect-only until the agent proposes again.
