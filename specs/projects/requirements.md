# Projects — Deprecated Requirements

The Project-specific identifiers below are canonical standing deprecations. Surviving repository, conversation, lifecycle, UI, and tool behavior is specified by its owning feature requirements.

## Deprecated Project-specific requirements

### REQ-PROJ-009: Project-owned squash-merge contract is unavailable

THE SYSTEM SHALL NOT expose Project as the authority for squash-merge completion

### REQ-PROJ-010: Project-owned abandon command is unavailable

THE SYSTEM SHALL NOT expose a Project-owned abandon command

### REQ-PROJ-011: Project-owned PR health is unavailable

THE SYSTEM SHALL NOT expose Project as the authority for PR health

### REQ-PROJ-014: Project grouping surfaces are unavailable

THE SYSTEM SHALL NOT expose Project switchers, grouping, tabs, or active counts

### REQ-PROJ-016: Standalone Project naming is unavailable

THE SYSTEM SHALL NOT expose standalone Project naming as product authority

### REQ-PROJ-023: Reserved compatibility identifier

THE SYSTEM SHALL NOT assign behavior to REQ-PROJ-023

### REQ-PROJ-026: Project-owned branch lifecycle verbs are unavailable

THE SYSTEM SHALL NOT expose Project-owned branch lifecycle verbs

### REQ-PROJ-027: Project-owned managed-mode completion is unavailable

THE SYSTEM SHALL NOT expose Project-owned managed-mode completion

### REQ-PROJ-030: Project-scoped PR freshness is unavailable

THE SYSTEM SHALL NOT expose Project-scoped PR freshness authority

### REQ-PROJ-031: Project-scoped PR context is unavailable

THE SYSTEM SHALL NOT expose Project-scoped PR context authority

### REQ-PROJ-032: Project-scoped PR refresh is unavailable

THE SYSTEM SHALL NOT expose Project-scoped PR refresh authority

### REQ-PROJ-034: Reserved compatibility identifier

THE SYSTEM SHALL NOT assign behavior to REQ-PROJ-034

### REQ-PROJ-035: Reserved compatibility identifier

THE SYSTEM SHALL NOT assign behavior to REQ-PROJ-035

### REQ-PROJ-037: Reserved compatibility identifier

THE SYSTEM SHALL NOT assign behavior to REQ-PROJ-037

### REQ-PROJ-061: Default-off managed journey

THE SYSTEM SHALL keep the managed Project journey disabled by default. WHILE the journey is enabled, THE SYSTEM SHALL accept a named Project with either one managed Git checkout and no shared folder, or two managed Git checkouts and one explicitly supplied shared folder. THE SYSTEM SHALL report unsupported shapes as unavailable without substituting another workspace policy or creating a shared folder. THE SYSTEM SHALL preserve the captured shape throughout publication, cancellation, binding, and restart, and SHALL NOT treat an absent required shared-link proof as a captured no-shared recipe.

### REQ-PROJ-069: Explicit existing checkout choice

WHEN creating a Project conversation, THE SYSTEM SHALL default to managed checkouts and allow an explicit choice to use the existing checkouts for all Git roots of that conversation. THE SYSTEM SHALL explain to the user and the agent that existing changes are visible, the checkouts are shared and the conversation is not isolated. For one Git root, THE SYSTEM SHALL use that checkout directly; for two Git roots and a shared folder, THE SYSTEM SHALL expose both original checkouts and the same live shared folder in an external conversation workspace. THE SYSTEM SHALL durably retain the selected policy, Project identity and ordered captured roots through retry, uncertain acceptance, recipe changes and restart. THE SYSTEM SHALL NOT silently fall back to another policy, perform automatic Git changes, claim ownership of original roots, or delete them.

### REQ-PROJ-062: Managed file authority

WHEN a managed Project turn accesses a file using its scoped managed-file capability, THE SYSTEM SHALL resolve the named checkout from the durable Project mapping and verify its identity before access. THE SYSTEM SHALL refuse a substituted or unavailable checkout without falling back to an original source checkout or another root.

### REQ-PROJ-066: Explicit managed checkout selection

WHEN an ordinary Project turn reads or lists checkout contents, or uses the scoped root-level create or edit tool, THE SYSTEM SHALL require the exact source-directory basename of a checkout captured in the published member mapping and SHALL expose the uniquely selectable checkout names to the turn. IF the name is missing, unknown, shared, or collides with any captured root basename, THEN THE SYSTEM SHALL refuse without selecting another root or admitting a file effect. THE SYSTEM SHALL bind admission to the selected checkout and its verified physical identity. Recovery SHALL identify the recorded historical checkout as unverified evidence without replaying or retargeting an effect.

### REQ-PROJ-071: Confined checkout inspection

WHEN an ordinary Project turn on Linux or macOS with verified kernel confinement capabilities lists a directory or reads nested UTF-8 text, THE SYSTEM SHALL confine the operation to a relative path in the explicitly selected managed or supplied Git checkout, including after reopening the published member. Listing SHALL be nonrecursive and both scan work and output SHALL be bounded. THE SYSTEM SHALL refuse traversal, links, unsupported file types, shared roots, Phoenix private data and log locations, recorded Project Git administrative locations, and effect custody. THE SYSTEM SHALL discard results if the verified member, checkout mapping, or turn authority no longer holds. On hosts without those capabilities, THE SYSTEM SHALL NOT advertise or perform listing or nested reads; the existing root-level read remains available under its existing authority. Inspection SHALL NOT change files, Git state, or write authority.

### REQ-PROJ-063: No-clobber creation

WHEN a managed Project turn creates a file using its scoped managed-file capability, THE SYSTEM SHALL validate the leaf name before durable admission and create it without replacing an existing directory entry. Durable admission establishes custody independent of subsequent turn cancellation or attempt reclaim: cancellation before filesystem dispatch SHALL produce a definite refusal with no file effect, while a dispatched operation SHALL retain custody through filesystem completion and settlement. An admitted or uncertain effect SHALL fence further creation in that checkout until its durable custody is resolved; inspection alone SHALL NOT authorize retry. IF creation succeeds but a subsequent write or synchronization fails, THEN THE SYSTEM SHALL report the partial effect and its inspection location.


### REQ-PROJ-064: Managed follow-up input identity

WHEN the ordinary conversation UI submits a new text-only follow-up to an authoritatively classified managed Project member, THE SYSTEM SHALL select literal-text expansion explicitly and retain that policy with the message identity through durable retry and replay. The classification SHALL NOT grant execution authority, and the server SHALL revalidate the member and workspace at admission. IF classification is unavailable or attachments are present, THEN THE SYSTEM SHALL preserve the unsent input and report that it cannot send. Existing queued messages SHALL retain their original expansion semantics.

### REQ-PROJ-065: Managed existing-file edit and recovery

WHEN an adopted ordinary direct turn edits a root-level UTF-8 file in an explicitly selected managed checkout, THE SYSTEM SHALL durably bind the expected and replacement content, target, tool call, custody workspace identity and recovery reference before exchange; refuse observed stale content; retain the actual displaced object privately on the same filesystem; and fence uncertain effects against replay. THE SYSTEM SHALL verify the workspace and checkout bindings before exchange and before reporting a usable recovery location. IF a binding is observed to change after dispatch, THEN THE SYSTEM SHALL preserve both objects, report uncertainty without advertising the replacement as the original, and provide authenticated recovery records and guidance without blind rollback. Recovery records SHALL remain discoverable after a cold reopen even if the workspace path no longer verifies. Success reports an observation at exchange, not a guarantee against later external writes. THE SYSTEM SHALL NOT modify original source checkouts, sibling checkouts, supplied folders or Git metadata.

### REQ-PROJ-067: Missing-root recovery preserves request identity

WHEN a managed Project creation attempt cannot validate a saved checkout or supplied shared folder because it is unavailable, THE SYSTEM SHALL identify the affected root and provide restoration guidance without provisioning a workspace. THE SYSTEM SHALL retain the objective, Project identity, ordered root kinds and locations, and immutable creation request across reload, and SHALL require an explicit retry after restoration. A missing-root response SHALL NOT assert that another concurrent attempt with the same request identity was not accepted. An explicit retry SHALL use that same identity and intent; an accepted matching request SHALL replay its original acceptance and captured roots, regardless of subsequent Project edits or archival. For a new admission, THE SYSTEM SHALL compare the expected ordered root kinds and locations against the active Project in the authoritative acceptance transaction. IF the Project is changed, archived or cannot be verified, THEN THE SYSTEM SHALL offer explicit review of the saved and current recipe and SHALL NOT replace the unresolved request with another Project or standalone creation. THE SYSTEM SHALL continue exact-ID observation while paused, uncertain or accepted. A missing observation SHALL NOT establish that a concurrent attempt cannot be accepted. THE SYSTEM SHALL NOT automatically retry a paused request, including after a missing observation or reload. The owner MAY explicitly settle the original request to determine whether it was accepted or to obtain a successor identity for a reviewed new attempt. Settlement SHALL compare the original intent and ordered recipe and SHALL NOT replace, fence, or conceal an existing mismatched job; it SHALL report a conflict instead. Only a settlement that establishes no job exists MAY fence the old identity and reserve a successor.

### REQ-PROJ-072: Durable paused request settlement

WHEN the owner settles an uncertain managed Project creation request with its original intent and ordered recipe, THE SYSTEM SHALL serialize settlement with creation admission. IF a job exists and matches that intent, Project identity, workspace policy and captured recipe, THEN THE SYSTEM SHALL durably return its original acceptance. IF a job exists and does not match, THEN THE SYSTEM SHALL report a conflict without fencing that request. IF no job exists, THEN THE SYSTEM SHALL durably reserve one stable successor request identity and fence every later admission of the old identity. Repeated settlement of the same submitted intent and ordered recipe SHALL return the same decision; a different submission SHALL be refused and SHALL NOT disclose the prior decision as its own. A missing observation alone SHALL NOT be treated as settlement. IF a previously accepted managed member has been deleted, THEN THE SYSTEM SHALL report a conflict instead of returning an acceptance or issuing a successor, and SHALL fence reuse of its request identity. A reserved successor SHALL be admitted only as a managed Project creation. Before validating the selected Project or its roots, THE SYSTEM SHALL atomically bind that successor to the submitted request fields and ordered roots; a different submission SHALL conflict. An explicit settlement of an unbound successor SHALL atomically bind and fence it before issuing one replacement. Subsequent admission SHALL replay only the matching accepted intent and recipe.

### REQ-PROJ-073: Managed Git-only workspace root

WHEN establishing a new managed Project workspace for exactly one captured Git checkout and no Shared directory, THE SYSTEM SHALL exclusively create the managed checkout at the external workspace path and use that verified checkout as the execution, Explorer, and local reveal root. THE SYSTEM SHALL preserve the layout of already prepared workspaces on retry and reopen and SHALL NOT adopt an unverified directory at the reserved destination. THE SYSTEM SHALL keep staging, displaced edits and observation evidence in a separate, verified private sibling on the same device and outside any Git worktree, including one rooted at the custody directory itself. IF the custody or its parent cannot be verified, THEN THE SYSTEM SHALL refuse the affected operation without changing the parent’s permissions.

### REQ-PROJ-068: Managed Project recipe editing and archival

WHEN an owner edits a saved managed Project, THE SYSTEM SHALL compare the complete submitted prior name and ordered recipe with the active Project in the same transaction as the replacement, refusing a stale or archived edit without discarding the draft. Changes SHALL affect only future admissions; accepted members retain their captured Project identity and roots. WHEN an owner confirms archival, THE SYSTEM SHALL compare the reviewed name and ordered recipe atomically with the active Project and refuse a changed or archived recipe. After successful archival, THE SYSTEM SHALL hide the Project from new selection and refuse new admissions and edits without deleting its roots, conversations, workspaces or History. An open member SHALL identify an archived Project. Paused creation requests SHALL retain their original identity and require explicit review and retry under REQ-PROJ-067.
