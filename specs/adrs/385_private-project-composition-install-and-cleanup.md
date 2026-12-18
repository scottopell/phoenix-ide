# ADR-385: Private Project composition install and cleanup are identity-bound under one lock

- **Status:** Accepted; supersedes ADR-384
- **Date:** 2026-12-11
- **Affects:** REQ-CCR-001, REQ-CCR-003, REQ-CCR-016

## Context

A multi-root Project composition is created from accepted workspace data but sits outside the database. Installation and cancellation cleanup can race with claim expiry, cancellation, takeover, crashes, and unrelated filesystem occupants. A path name and owner marker alone do not establish ownership. Before publication the composition is private creation/recovery machinery. The runtime user may also run hostile processes under the same UID, so private permissions cannot be presented as a defense against that adversary.

ADR-384 correctly selected claim-CAS install authority, a destination-keyed lock, and physical identity checks, but left cancellation cleanup unperformed and did not specify the complete cleanup protocol or make the hostile same-UID boundary sufficiently explicit. This ADR replaces that decision with the following bounded lifecycle. It does not define ordinary Close or Project retirement behavior and makes no claim about root-privilege exposure being realized.

## Options considered

- **Keep composition cleanup unresolved and leave installed directories indefinitely:** preserves ADR-384's conservative behavior but does not complete durable creation cancellation cleanup.
- **Delete by path and marker without the destination lock:** simpler, but permits a successor install or path replacement to race cleanup and makes an owner marker alone act as authority.
- **Use the same destination lock for install and durable cancellation cleanup, each bound to immutable database authority and physical identities:** chosen; serializes Phoenix workers, recovers exact owned state, and leaves ambiguous filesystem state untouched.
- **Treat private modes or same-UID process separation as a security boundary:** rejected; a process with the same UID can bypass discretionary file permissions and interfere with the filesystem.

## Decision

A multi-root composition is staged only beneath its exact persisted Phoenix runtime-owned parent. Until publication, neither its directory nor a member root is exposed as a conversation root, child working directory, or published Project root. This decision does not define Close or Project retirement behavior. Root privilege, root-owned staging, and privilege elevation are outside this decision; it makes no claim that any such exposure has occurred.

One exclusive lock keyed to the exact destination serializes all Phoenix composition filesystem inspection and mutation, including stage preparation, installation, and cancellation cleanup. The persisted authority binds the accepted request identity, product conversation identity, immutable plan fingerprint, ownership token, destination, physical parent identity, and any stage physical identity durably recorded after this invocation creates the stage directory with create-new semantics. Directory creation and persistence of its observed identity are distinct steps: a crash in between leaves an unadoptable, non-removable directory. A marker is corroborating exact ownership evidence; it is not independent authority. A persisted plan remains authoritative on replay and is never relocated to a newly selected path.

Install obtains the destination lock before inspecting stage or destination. It validates the exact parent and stage identities, exact marker, and expected entries. An exact already-installed destination is permitted as replay only if its persisted physical identity, exact marker, and expected contents match the immutable authority and no unexpected stage is present simultaneously; an unrelated destination occupant or simultaneous stage/destination state fails closed. An absent stage identity never authorizes adoption. Each install attempt performs an immediate SQLite authorization transaction bound to that worker and its held destination lock, matching the exact request, product, plan, token, destination, parent and stage identities to the current live claim. The transaction's final claim-time sample decides lease validity; cancellation or takeover that commits first defeats authorization, while expiry is a time comparison rather than a competing commit. Only after this transaction succeeds may that worker perform the no-replace filesystem rename, outside the database transaction. A successor must obtain the same lock and may perform read-only inspection before reauthorization, but must independently reauthorize under its own live claim before any filesystem mutation or resumption; no prior worker's ephemeral authorization carries over. After installation, the worker must recheck the live claim and accepted workspace before readiness or publication; revocation after authorization can leave an installed composition but cannot authorize stale readiness or publication.

Cancellation cleanup first resolves whether exact composition authority exists; if it does not, it performs no composition filesystem inspection or deletion and does not acquire the destination lock. When authority exists, cleanup obtains the same destination lock as installation, then performs read-only checks of the exact persisted authority, physical parent and target identities, and exact marker/allowed contents. Only after those checks succeed does a live-claim-fenced database transaction bound to the held lock commit or refresh the exact cleanup intent. The worker then removes only the exact Phoenix-owned empty stage or installed directory through directory-relative operations. The database persists cleanup intent and durable completion, but not marker-unlinked progress or target absence: those are physical observations made under the destination lock. A missing marker or target is accepted during validation only if the exact cleanup intent was already durably committed before that observation and the remaining path/identity checks show no replacement or ambiguity. Thus, a first attempt cannot infer ownership from absence; a retry after committed intent can reconcile a crash after marker unlink or target removal. Paths replaced, simultaneous stage and destination occupants, identity mismatches, unexpected entries, or unavailable safe directory-relative operations fail closed and remain unresolved. No path name, marker, current claim read, or retry may expand recorded authority. Durable composition cleanup completion reports only the cleanup sub-operation; it does not establish overall Project or conversation cancellation completion.

The lock, directory modes, marker, and identity checks serialize Phoenix workers and detect accidental replacement; they do not isolate against a hostile process running as the same UID. No same-UID containment or defense is claimed, and links in the composition do not transfer ownership of their targets.

## Consequences

- **Positive:** install and cancellation cleanup share one serialization boundary; crash recovery can recognize only exact persisted stage or destination identity; stale claims cannot resume or publish; unknown occupants remain untouched.
- **Negative:** filesystem interference, identity loss, non-empty compositions, or unsupported safe operations can leave composition cleanup unresolved for operator intervention. The private composition does not defend against hostile same-UID processes.
- **Neutral:** rename may complete after authorization even if cancellation commits later; cleanup intent and same-lock reconciliation govern subsequent removal. Composition cleanup completion is not overall cancellation completion.

## References

- [ADR-384](384_project-composition-install-authority-is-claim-cas.md)
- [ADR-068](068_work-children-share-parent-development-trust.md)
- `Database::authorize_project_composition_install`
- `Database::complete_project_composition_cleanup`
- `project_workspace_composition::install`
- `project_workspace_composition::remove_owned`
- `specs/conversation-creation/requirements.md`
- `specs/conversation-creation/project-composition.allium`
