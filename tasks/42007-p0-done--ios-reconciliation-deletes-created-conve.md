# iOS: reconciliation can delete a conversation created on the device, with its queued messages

A conversation created in the app is stored without a ProductConversation identity, so its row id stands in for one. Aggregate reconciliation can then read the stand-in as a removed ProductConversation and delete the row's session, snapshot and outbox. Words not yet accepted by the server are lost. Deviation from REQ-IOS-005. Fixing it needs the user's go-ahead.

## Mechanism
1. `NewConversationView.create` upserts row X with no `product_conversation_id`; `ConversationListStore.upsert` maps X to X. `AppModel.handleSessionConversationUpdate` and `mergeAggregateProjection` later stamp X into `product_conversation_id` and the list cache.
2. `reconcileListThenResumeAndDrain` captures `locallyOwnedOrdinaryAggregates()` (`X: {X}`) before fetching the list.
3. The fresh list has `product-...` for X, so `removedAggregateIds` returns X. Only provisioning shells are preserved.
4. `removeProductHistoryLocally` clears the outbox, hard-deletes the session, tombstones X, and drops the surviving conversation from the list.

It needs no list refresh to have succeeded between creation and reconciliation, and the row to be past provisioning. A scratch unit test over steps 2 to 4 emptied an outbox holding a queued message, both for an idle row and for one that went from provisioning to idle.

## Scope
iOS only, no wire change.
- Record which response supplied each identity (list, Product History, lookup). Do not stamp stand-ins. A cached non-nil identity does not prove a server relation, and neither does equality: after migration 070 a migrated root's identity equals its row id.
- Never count a stand-in as owned or removed, and never remove state for a row that the applied list or a known server relation places in a surviving ProductConversation.

## Done when
- Tests fail before the fix and pass after it: created row idle, provisioning then idle, before and after `init` updated the row, and after relaunch from that cache. Session, outbox and snapshot are kept and no tombstone is installed.
- A migrated root whose identity equals its row id is kept while listed and removed once the server deletes it.
- A still-provisioning conversation is kept and not listed twice.
