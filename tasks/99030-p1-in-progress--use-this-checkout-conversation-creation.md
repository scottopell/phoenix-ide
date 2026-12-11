# "Use this checkout" vs "Create a managed worktree" at conversation creation

## Why

A developer works with several coding agents in one Git checkout so each sees the others' uncommitted files. Today Phoenix cannot join that setup: creating a conversation in a Git directory always makes a detached, Phoenix-owned worktree. The user needs an explicit, per-conversation way to say "work in this directory as it is".

This is a per-request choice, not a lifecycle-mode picker, not a global preference, and not a migration.

## Product behavior

Two choices for a conversation created in a Git checkout:

- **Create a managed worktree** — default and today's behavior, unchanged.
- **Use this checkout** — explicit opt-in. The conversation's working directory is the exact directory the user selected, on its current branch, with its existing changes. Phoenix creates no worktree, branch, pin or reservation, and does not switch branches, reset, clean or stash anything. It never claims ownership of the checkout: Close, creation cancel/failure/retry, startup recovery and rollback must leave the directory, branch, index, dirty files and untracked files exactly as found.

UI copy (exact labels): `Use this checkout`, `Create a managed worktree`. Under "Use this checkout", a visible warning: other tools can edit these same files, and sharing a checkout does not coordinate simultaneous writes. Shown only when the selected directory is a Git checkout (`validate-cwd` `is_git === true`); hidden otherwise.

Same explicit intent on the native Coordinator `create_conversation` tool, local and saved-peer. A target that cannot honor it fails explicitly, with nothing created and no silent worktree fallback.

## What the code already gives us (verified at 532b421)

- `creation_worker.rs` (`process_claimed_product_creation`, ~l.123-372): `repo_root = if direct_gateway { None } else { discover_product_repository(cwd) }`. A `Some(repo_root)` takes the worktree branch (pin, reservation, `git worktree add --detach`, `DetachedProductCreation`/`AllocatedWorktree`). The `None` branch already yields `ConvMode::Direct` + `AuthorityKind::Direct` + `EnvironmentContext::UnownedCwd { cwd }`, with no pin, reservation or staging. "Use this checkout" should reuse that branch for non-Slack origins; the Slack gateway keeps its own `direct_gateway` rule untouched.
- Ownership safety already holds for `UnownedCwd`: close only removes worktrees for `allocated_worktree` scopes (`rerunnable_close.rs`, `close_simple/host.rs`); creation cleanup (`cleanup_unpublished_product_staging_path`) needs both `staging_repo_root` and a durable ownership-token reservation, and Direct has neither. **Pitfall:** `publish_product_creation_atomically` writes `staging_path = cwd` for `UnownedCwd`, and its `git_facts_match_environment` check would accept `UnownedCwd` + `Some(git_publication)`. The shared path must publish `git_publication: None`; add a guard and test so `UnownedCwd` can never carry staging repo/OID facts.
- No unique index on cwd across `work_scopes`; resource scopes are keyed by work-scope id, so several shared conversations can coexist.
- Git awareness for Direct conversations comes from cwd discovery (git handlers, PR status). Hidden `GitRepository`/`WorkScope.repository` attachment is still behind the legacy-Project authority (ADR-035, REQ-GITREP-009), so do **not** attach a repository in this slice. Verify read-only Git features (diff, branch, PR association, file-explorer status) work for a shared conversation and record any that do not.
- The Direct system prompt already says "working directly in this directory with no branch isolation. Changes happen on the current branch."
- Also check that Direct-mode lifecycle tools (`propose_task` approval, Work sub-agents) do not create a worktree or branch inside a shared checkout without an explicit user action; Work sub-agents of a Direct parent are Direct (`runtime.rs` ~5086) and write in the shared directory, which the docs should state.

## Design

1. **Typed intent, one name everywhere.** `workspace`: `managed_worktree` | `use_this_checkout`, a Rust enum (ts-rs where it crosses to the UI), not a bool or string.
   - HTTP `CreateProductConversationRequest` (`api/types.rs`, `deny_unknown_fields`): optional `workspace`; omitted = `managed_worktree`.
   - `ProductCreationIntent` (`phoenix-db/src/product_creation.rs`): new field, included in `matches_retry` and `live_intent`. Omission means managed — **not** "inherit the stored value": retrying a stored `use_this_checkout` job with the field changed or omitted is a `Conflict`, as for any other intent field.
   - `conversation_actions.rs` `resolve_intent` (Existing and New paths), local native (`conversation_action_tools.rs`) and federated (`CreateSource::Federated`) all pass it through the same acceptance path. Other `CreateProductConversationRequest` constructors (slack_gateway driver, send_chat_service, continuation_service/manual, product_conversations, global_read, executor, tests) set the managed default.
2. **Persistence.** New column on `product_creation_jobs`: `workspace TEXT NOT NULL DEFAULT 'managed_worktree' CHECK (workspace IN (...))` (precedent: migration 201 `access_plan`). Next migration is 204 on main, but the in-flight `coordinator-wait-coverage` branch adds `task_proposal_decisions.sql`; take the next free number at rebase time. Update the INSERT/SELECT/RETURNING column lists and row decoder, `EXPECTED_MIGRATION_TAIL`, add a migration test with the in-memory-prefix pattern (old rows read as managed) and a registered-migration/rollback test like the neighbours. Check `specs/compatibility/requirements.md` before adding any downgrade claim; add none.
3. **Worker.** In `process_claimed_product_creation`, when `workspace == use_this_checkout`: still run `discover_product_repository` to confirm the directory is a Git checkout, but skip pin / reservation / lock / `git worktree add` / `git_publication`; traverse stages exactly as the non-Git Direct path does. If the directory is not a Git checkout, fail explicitly (no silent Direct downgrade). The conversation `cwd` is the requested directory verbatim, not the repo root.
4. **Recovery row.** `ProductConversationCreationRecoveryRow` (ts-rs) gains the field so "Start over" (`startOverFromCreation`) restores the choice.
5. **Web UI.** `useCreateConversation.ts`: state, `createRequest`, `startOverFromCreation`, and `immutableCreationIntent()` — include the field only when non-default so existing intent strings and stored requests are unchanged, and a changed choice rotates `request_id`. `productCreationStore.ts` `isCreateRequest`: accept absent or one of the two values (no IndexedDB version bump). Radio/segmented control in `ConversationSettings`/`SettingsFields` with the warning; reset to managed when the directory is not Git. Add the type in `ui/src/api.ts`.
6. **Coordinator native tool.** `CreateRequest::Create` gains optional `workspace`; update `schema_without_instance`, the description literal, the hardcoded guidance strings in `create_request_guidance`/`parse_create_request`, and `strict_schema_catalog_tests.rs`. Local path sets it on the `CreateProductConversationRequest`.
7. **Saved-peer.** `NativeCreateRequest` is `deny_unknown_fields`. Send `workspace` only when it is `use_this_checkout` (managed requests stay byte-identical, so older peers keep working). Do **not** add a field to `NativeCreateOptionsResponse` (also `deny_unknown_fields`; it would break older callers). An older peer rejects the unknown field before mutating anything with a 422; `remote_native_create` currently routes that into the reconcile/uncertain path. Make this a definite explicit failure ("destination does not support Use this checkout; nothing was created") with no local or other-peer fallback (REQ-FED-021/024). Test with a strict stub peer that rejects the field.
8. **Display.** A shared conversation must not be described as having a managed worktree (`ChainWorkIdentityBlock`, `conversationIdentity.ts` labels, close dialog). Add a small "Shared checkout" label only if the current Direct labels mislead. Keep the Close dialog accurate (Close never touches the checkout).
9. **Out of scope.** Slack gateway Direct behavior, `/api/conversations/new`, iOS and `phoenix-client.py` (optional field; unaffected), any lifecycle-mode picker, global preference/policy, migrating existing conversations, repository attachment, and the Coordinator blocking-state audit (branch `coordinator-wait-coverage`; it also touches `federation.rs` and migrations — expect a trivial rebase conflict, do not pull its work in).

## Specs and docs (timeless, no task/PR refs)

- `specs/conversation-creation/requirements.md`: amend REQ-PROJ-001/002 (the "no lifecycle-mode picker" rule stays; add the per-request workspace choice and the non-ownership contract) and the REQ-CCR intent/retry-identity text; mirror in `conversation-creation.allium` (intent field; no staging or reservation for shared); `executive.md` status row.
- `specs/federation/requirements.md` REQ-FED-022/024: the field and the explicit unsupported-destination failure.
- `specs/work-lifecycle`: Close of a shared conversation releases nothing Git-owned.
- New ADR recording why this is a request field and not a mode or preference. Use the next free number at rebase time (371 is claimed by two sibling branches).
- Short product doc in `docs/` describing the two choices, the warning, and Coordinator/peer behavior.

## Verification (throwaway temp Git fixtures only; never touch a real checkout)

- Shared path: dirty tracked file + untracked file + non-default current branch + exact requested subdirectory are byte-identical after create → close; after create → cancel before publish; after failed creation; after retry of the same `request_id` (replay returns the same aggregate, no second effect); after startup reconciliation of an accepted-but-unprocessed job. Assert no `git worktree list` growth, no new branches/refs, HEAD/index unchanged, no `.phoenix/worktrees` created.
- Two concurrent shared conversations on one directory both publish with distinct work scopes/resources; closing one leaves the other and the checkout intact. A shared and a managed conversation in the same repo: closing the managed one removes only its own worktree.
- Default path: omitted field and explicit `managed_worktree` both produce today's detached worktree; non-Git directory unchanged; Slack gateway unchanged; `use_this_checkout` on a non-Git directory fails explicitly.
- Retry identity: same id + same choice replays; same id + changed or omitted choice conflicts; old stored row reads as managed.
- Guard test: `UnownedCwd` with Git staging facts is rejected at publish.
- Coordinator: local create with/without the field; schema/description tests; federated create against a new peer (two-instance fixture) and against a peer that rejects the field (explicit failure, nothing created, no fallback); managed federated request wire bytes unchanged.
- UI (vitest): both labels, warning text, default selection, hidden for non-Git/unknown dir, payload omits the field for managed and sends it for shared, `immutableCreationIntent` stability, stored-request parse with/without the field, Start over restore. One browser pass against `./dev.py up` with screenshots for the PR.
- `./dev.py codegen` and `./dev.py check` green; Allium/spec-shape validation for touched specs.

## Delivery

One focused PR from a new branch. Run phoenix-adversarial-review and address findings; all required checks green. PR body (prs-for-busy-folks) carries the evidence: test names and results, screenshots, and the unsupported-peer result. **No merge, no deploy.** Report to the coordinator immediately if a real checkout would need touching, the migration number collides, repository attachment turns out to be required for Git-aware features, or the older-peer failure cannot be made explicit without a protocol change.
