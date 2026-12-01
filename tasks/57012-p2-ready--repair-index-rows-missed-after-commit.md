Seven writers commit a message and then index it on a second connection, best effort: `add_message`, `add_message_with_seq_and_terminal_obligation`, `add_message_with_seq_and_origin`, `add_message_with_seq_at`, `add_message_and_clear_provider_replay_with_origin`, `materialize_conversation_creation_runtime` and `update_tool_message_content`. A failure is logged ("startup reconcile will repair") and the row stays missing or stale. Palette search checks the freshness of every searchable conversation, so one such row refuses every palette search until a restart. No failure is logged in the nine log files read on 2026-12-01.

Options:

1. Recommended: when a freshness check finds specific stale rows, repair those (the matching rule of `compare_page` and `reconcile_message` by id exist) and refuse only if that fails. The repair is a write on a read request: it needs the local-authority admission, must not run twice for one row under concurrent searches, and changes the Allium contract, which says a search starts no pass.
2. Index in the message's own transaction, as Close does. Removes the cause, but a damaged index would then stop messages from being saved.

Also: a rollback test for Close. With the FTS table dropped, the finish transaction must leave the conversation open and write no outcome row.
