# ADR-345: iOS creates conversations through product creation

- **Status:** Accepted
- **Date:** 2026-12-01
- **Affects:** REQ-IOS-009

## Context

iOS posted to `/api/conversations/new` without a mode, which is Direct: every tool, in the directory itself, at once. The web creates through `/api/product-conversations/new`, which gives a Git repository its own worktree and no writing tools until a plan is approved. The user asked that iPhone chats plan first.

## Options considered

1. Keep Direct, and let the form ask for a worktree. The safe way would be a choice made each time.
2. Product creation, falling back to Direct when it fails. A failure would silently do what the user asked not to happen.
3. Product creation only.

## Decision

Choose option 3.


iOS uses product creation only. The Direct endpoint and its client are removed, so no failure can fall back to it. A request and its identifier are saved before the first send and replayed unchanged; after the server has answered, it is only asked about. A request leaves the device only when the server published it, rejected it, or answered for it and the user stopped showing, edited or discarded it; when the user stops showing one saved for another server; or with the local data. Another server is one at another address: two names of one server look like two.

An attempt that an earlier version saved for the Direct endpoint is neither replayed nor converted, since it may have arrived. Its text is put back in the form with a warning.

## Consequences

- **Positive:** A chat started on the phone in a repository cannot change the user's checkout, and a lost answer cannot make a second chat.
- **Negative:** It starts from a fresh fetch of origin's default branch, and does not see the user's branch, uncommitted or unpushed work. The form says so.
- **Negative:** Creation takes longer, and fails when origin cannot be reached.
- **Negative:** While the server has not answered, only the same request can settle it, so there is no way to give up on it.
- **Negative:** The form sends it, not a background task, so a saved request may never have left when the app is closed. The + button is marked while one is saved, and the form stays open while it is sent.
