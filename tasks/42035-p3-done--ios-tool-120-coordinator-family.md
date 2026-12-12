Part of 04007. One shared renderer for Ember's coordination tools (crates/phoenix-ide/src/coordinator_tools.rs, conversation_action_tools.rs): create_conversation, read_conversation, continue_conversation, close_conversation, rename_conversation, send_conversation_message, search_conversations, watch_conversation, unwatch_conversation, list_watched_conversations, read_event_evidence, resolve_reference, read_authority, previous_transcripts, query_database, work_scope_load, prepare_goal, read_goal, reminders, tracking, read_automatic_continuation and slack_gateway_reply. A one-line summary per tool naming its target (conversation title or slug, query, reminder), and the result collapsed. Specialize a tool later only where the summary is not enough.

## Resolution (2026-12-12)

One card for all 22 tools (`CoordinatorUseCard`, `CoordinatorResultCard`).
- **The call:** the tool and one line naming its target, from fields set per tool (`CoordinatorTool.targetFields`). A message shows its target and text; a tool about nothing in particular shows just its name.
- **The result:** summed up by its `status` or `outcome` when it is JSON with one, else by its first line; the whole of it is behind "Show result" (at most 8,000 characters drawn) and copyable.
- Refusals and empty results keep the generic card.
- No tool needed a card of its own yet.
- Fixture `coordinator`; `CoordinatorToolTests`.
