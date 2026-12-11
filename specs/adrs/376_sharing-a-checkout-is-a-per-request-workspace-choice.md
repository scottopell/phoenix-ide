# ADR-376: Sharing a checkout is a per-request workspace choice

- **Status:** Accepted
- **Date:** 2026-12-11
- **Affects:** REQ-PROJ-001, REQ-PROJ-002, REQ-PROJ-029, REQ-CCR-001, REQ-CCR-013, REQ-FED-022, REQ-FED-024, REQ-WL-002b

## Context

Ordinary creation in a Git checkout always allocates a Phoenix-owned detached worktree ([348](348_new-conversations-have-one-shape.md)). Developers who run several coding agents in one checkout so each sees the others' uncommitted files cannot add Phoenix to that setup without copying their changes into a separate worktree. A non-Git directory already produces a Direct conversation that owns nothing in its working directory, and Close, cancellation and recovery already act only on resources Phoenix allocated.

The choice has to survive durable retry, reach the Coordinator's native creation (local and saved peer) and the web form, and leave the default untouched.

## Options considered

1. **A global or per-project preference.** One setting would silently change what every creation does, and a retry could replay under a different setting than the first attempt.
2. **A lifecycle-mode picker (Direct, Work, Branch).** This is the picker [348](348_new-conversations-have-one-shape.md) removed. It conflates what the conversation owns with how work is organised.
3. **An explicit per-request `workspace` field**: `managed_worktree` (default) or `use_this_checkout`, frozen with the durable creation intent.
4. **A new work-scope environment kind for shared checkouts.** The existing unowned-directory environment already means "Phoenix owns nothing here"; a new kind would duplicate it.

## Decision

Option 3. `workspace` is part of the immutable creation intent: stored in its own NOT NULL column that defaults to `managed_worktree`, compared on replay, and carried by the HTTP request, the Coordinator `create_conversation` tool and the federated native-create request. Omission means `managed_worktree`; a retry that omits or changes the choice conflicts rather than inheriting the stored one.

`use_this_checkout` reuses the existing unowned-directory conversation shape on a directory that is verified to be a Git checkout. It records no starting pin, reservation, staging path or repository root, so every cleanup path that requires those has nothing to act on. Publishing an unowned directory together with Git staging facts is rejected structurally. A directory that is not a Git checkout is refused rather than created as an ordinary Direct conversation.

Over federation the field is sent only when it is `use_this_checkout`, so managed requests are byte-identical for older destinations. A destination that predates the field rejects the unknown field before creating anything; the source reports that as an explicit rejection and does not fall back to a worktree or another destination. The create-options response gains no field, because callers reject unknown fields.

## Consequences

- **Positive:** the default path and every stored row keep their meaning; shared and managed conversations coexist in one repository and close independently; no new cleanup logic exists to get wrong.
- **Negative:** Phoenix cannot coordinate writers in a shared checkout and says so in the UI. Work sub-agents of a shared conversation write in the same directory. Git awareness for these conversations is limited to what is discovered from the working directory; no hidden repository attachment is made.
- **Neutral:** an older saved peer reports an opaque rejection rather than a named unsupported-capability error.

## References

- [348](348_new-conversations-have-one-shape.md), [300](300_close-is-a-rerunnable-inspect-then-retire-loop.md), [243](243_federated-native-create-and-rename-use-destination-actions.md)
- `ProductCreationWorkspace`, `process_claimed_product_creation`, `require_git_checkout`, `remote_native_create`
- `specs/conversation-creation/requirements.md`, `specs/federation/requirements.md`, `specs/work-lifecycle/requirements.md`
