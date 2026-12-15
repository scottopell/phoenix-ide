# Durable Conversation Creation

## User Story

As a developer starting a Phoenix conversation, I need Phoenix to accept one durable creation job per request, publish the conversation only when its starting state is whole, and recover safely across retries or crashes, so that creation never duplicates Git resources, mutates the wrong repository state, or leaves me with an ambiguous starting workspace.

## Requirements

### REQ-CCR-011: Ordinary Creation Model Default

WHEN ordinary conversation creation omits a model selection
THE SYSTEM SHALL use the available registry product default independently of repository presence or conversation workspace mode
AND SHALL NOT substitute an auxiliary cheap-model choice

WHEN creation supplies an explicit supported model selection
THE SYSTEM SHALL preserve that selection independently of the product default
AND SHALL preserve supported explicit reasoning-effort and request-speed selections

WHEN effort or request speed is omitted
THE SYSTEM SHALL use the selected model's native effort semantics and Standard request speed

**Rationale:** Workspace provisioning is not a model preference. Ordinary coding conversations use the product default, while explicitly cheap auxiliary tasks and specialized worker selections retain their own selection contracts.

---

### REQ-PROJ-000: Conversation Working Directory Root Floor

WHEN a conversation is resumed with a working directory or creation names an existing directory
THE SYSTEM SHALL resolve symlinks and parent-directory traversal before accepting the path
AND reject the working directory if it resolves to the filesystem root
AND reject the working directory if the system cannot prove it is an existing directory

WHEN ordinary ProductConversation creation names a missing directory beneath the server home directory or `/tmp`
THE SYSTEM SHALL accept only an absolute path with no parent traversal whose nearest existing ancestor resolves beneath an allowed root
AND SHALL persist the normalized directory intent without creating it during request validation or durable acceptance
AND the claimed creation worker SHALL revalidate the allowed canonical ancestor and idempotently create and canonicalize each missing path segment after durable acceptance before repository detection or publication
AND a terminal creation outcome SHALL preserve those selected working-directory segments because their existence does not prove exclusive Phoenix ownership
AND automated cleanup SHALL remain limited to staging resources whose Phoenix ownership is proven exactly

WHEN a sub-agent working directory is inherited from its parent or supplied as an override
THE SYSTEM SHALL apply the same validation before the sub-agent conversation is persisted or run

**Rationale:** A system-root working directory makes relative tool paths resolve from the
entire filesystem. Even read-only tools can consume unbounded resources when search or
listing operations start at the filesystem root, so the root floor is independent of
conversation mode and write permissions.

---

### REQ-PROJ-001: Open a Git Repository as a Hidden Conversation Repository

WHEN the user creates a new conversation by providing a directory path
AND the request is not the explicit gateway Direct/no-repository intent defined by [Slack gateway](../slack-gateway/requirements.md) REQ-SG-008
THE SYSTEM SHALL detect whether the directory is inside a git repository
AND create the conversation as an Open Git-backed conversation without asking the user to choose Explore, Work, Managed, or Branch lifecycle modes
AND resolve any existing hidden `GitRepository` into typed pre-scope provisioning evidence
AND, unless the request explicitly chooses `use_this_checkout` under REQ-PROJ-030, provision one Phoenix-owned disposable worktree using the repository's canonical default-branch starting point
AND, only after provisioning resolves the starting commit and creates the worktree, create one `WorkScope` attached to that hidden `GitRepository`
AND derive the ProductConversation's repository context through that attached `WorkScope`
AND start that worktree at detached `HEAD`

WHEN the directory is NOT inside a git repository
THE SYSTEM SHALL create the conversation in Direct mode (REQ-PROJ-018)
AND leave any `WorkScope.repository` attachment empty

WHEN the trusted Slack gateway supplies its explicit Direct/no-repository creation intent
THE SYSTEM SHALL create an ordinary Direct conversation at the server home directory without Git discovery changing the requested shape or attaching a hidden `GitRepository`
AND SHALL retain ordinary durable creation, root-floor validation, model defaults, and permission behavior
AND SHALL NOT expose this exception as a new mode picker for ordinary directory-based creation

**Rationale:** Users think in terms of codebases, not raw directories. Phoenix may normalize that codebase to a hidden GitRepository record, but conversation creation remains a user-facing vertical slice that starts from one disposable Phoenix-owned workspace rather than asking the user to pick repository lifecycle variants up front.

---

### REQ-PROJ-002: Git-Backed Creation Has No Mode or Branch Picker

WHEN the user creates a new conversation for a Git repository
THE SYSTEM SHALL NOT ask the user to choose Managed, Work, Branch, Explore, or equivalent lifecycle modes
(the workspace choice in REQ-PROJ-030 selects what the conversation owns, not a lifecycle mode)
AND SHALL NOT ask the user to choose a starting branch for ordinary conversation creation
AND SHALL start from the repository's canonical default-branch commit in the detached disposable worktree defined by REQ-PROJ-001

WHEN a conversation is created for a non-Git directory
THE SYSTEM SHALL initialize it in Direct mode by default
AND provide full tool access (bash, patch, all tools)

**Rationale:** Unified creation removes branch- and mode-selection ceremony from ordinary conversation creation. Git-backed conversations begin in the same Phoenix-owned disposable workspace model; chat-only conversations remain Direct because there is no repository-backed worktree to provision.

---

### REQ-PROJ-005: Worktree Paths Are Unique by Construction

WHEN a worktree is created for a Git-backed ProductConversation
THE SYSTEM SHALL place it at `.phoenix/worktrees/{product-conversation-id}/` relative to the
repository root
AND ensure `.phoenix/` is excluded through the repository's local Git common-directory `info/exclude` file without rewriting the user's tracked `.gitignore`

WHEN two conversations create worktrees for the same GitRepository simultaneously
THE SYSTEM SHALL create separate directories for each
AND the directories SHALL share no file paths

**Rationale:** Deriving the worktree path from the ProductConversation ID makes collisions
structurally impossible without a lock registry. Each conversation gets a fully isolated
physical directory. Multiple work-capable conversations on the same repository can coexist
because their code changes never share a directory.

---

### REQ-PROJ-005A: Reserved compatibility identifier

THE SYSTEM SHALL NOT assign behavior to REQ-PROJ-005A

---

### REQ-PROJ-017: Record One Pinned Starting Commit Without Fallback Semantics

WHEN Phoenix provisions a Git-backed disposable worktree
THE SYSTEM SHALL resolve exactly one starting commit before materializing the worktree
AND SHALL record that pinned exact commit together with the authoritative canonical default-branch identity that produced it
AND SHALL record the worktree path only after materialization succeeds
AND SHALL NOT persist a stale/local canonical fallback result, an unresolved provisioning result, or missing-as-implicit worktree metadata as creation success
AND SHALL NOT require conversation ownership semantics to include a selected branch name, a dedicated branch-type discriminator, or a Phoenix-owned branch-lifecycle field

THE Direct mode SHALL carry no Git-backed worktree metadata

WHEN a Git-backed conversation later closes
THE SYSTEM SHALL release the same ProductConversation-scoped worktree according to the Close contract
AND SHALL NOT infer any branch-ownership mutation from the recorded starting provenance

**Rationale:** Users still need to know where a conversation started, but creation records one exact pinned starting fact rather than a fallback ladder, staged unresolved shell, or owned branch lifecycle.

---

### REQ-PROJ-022: Default-Branch Materialization Uses Authoritative Origin or Exact Local Main Only

WHEN Phoenix materializes the starting commit for a new Git-backed conversation, a Start-in-new-conversation spawn, or a follow-up conversation
THE SYSTEM SHALL first detect whether the repository has a remote named `origin`

WHEN remote `origin` exists
THE SYSTEM SHALL hold the `RepositoryMutationLock` while discovering the remote's current authoritative default branch and fetching that branch tip fresh for provisioning
AND SHALL provision from the freshly fetched authoritative default-branch tip at detached `HEAD`
AND SHALL treat any remote-default discovery failure, authentication failure, authorization failure, transport failure, or fetch failure as an explicit retryable creation-job failure
AND SHALL NOT fall back to cached remote state, previously observed canonical-default facts, local branch tips, the currently checked out branch, another arbitrary ref, or a synthetic default

WHEN remote `origin` does NOT exist
THE SYSTEM SHALL resolve only the exact OID of local `refs/heads/main`
AND SHALL provision from that exact commit at detached `HEAD`
AND SHALL treat a missing local `refs/heads/main` or an unresolvable local `refs/heads/main` OID as an explicit retryable creation-job failure
AND SHALL NOT fall back to another local branch, HEAD, a remote-tracking ref, or a synthetic default

THE SYSTEM SHALL pin the exact starting OID once for the accepted creation job
AND SHALL NOT refresh, rediscover, or replace that pinned OID on retry, restart, claim replacement, publication, or runtime bootstrap after it has been recorded

**Rationale:** Ordinary conversation provisioning needs one truthful starting-point rule. Either Phoenix provisions from the current authoritative `origin` default branch after a fresh fetch, or—when no `origin` exists—from the exact local `main` ref. Anything else is guesswork.

---

### REQ-PROJ-028: Worktree Provisioning Happens at Git-Backed Conversation Creation

WHEN a Git-backed conversation is created
THE SYSTEM SHALL create the disposable worktree immediately
AND SHALL start it from the repository's canonical default-branch commit at detached `HEAD`
AND the agent SHALL read from that worktree rather than from the main checkout

WHEN task approval later grants write authority
THE SYSTEM SHALL continue using the same worktree rather than creating a second workspace

WHEN a Git-backed conversation closes without ever receiving write authority
THE SYSTEM SHALL still clean up the disposable worktree through the ordinary Close/reconciliation path

**Rationale:** Planning and implementation should observe the same isolated filesystem view. Provisioning the detached worktree at conversation creation preserves that continuity without introducing branch-selection semantics.

---

### REQ-PROJ-029: No Branch Picker in Ordinary Conversation Creation

WHEN the directory is a Git repository
THE SYSTEM SHALL NOT show a branch picker or branch-specific mode picker for ordinary conversation creation
AND SHALL NOT require the user to select a base branch or destination branch before starting the conversation

Branch discovery and checkout capabilities MAY still be reused later inside the disposable worktree when the user or agent needs to inspect or switch repository state.

**Rationale:** The unified creation flow optimizes for starting work quickly. Branch choice remains a repository operation available later, not a prerequisite lifecycle decision.

---

### REQ-PROJ-030: A Git Checkout Can Be Used Without Phoenix Owning It

A creation request MAY carry one explicit `workspace` choice: `managed_worktree` or `use_this_checkout`. Omission SHALL mean `managed_worktree`, the behavior of REQ-PROJ-001. The choice is per request: it SHALL NOT be a global, per-user, or per-directory preference, a lifecycle mode, or a stored default.

WHEN a request chooses `use_this_checkout` for a directory inside a Git checkout
THE SYSTEM SHALL create the conversation with that exact directory as its working directory, on the checkout's current branch with its existing tracked, staged, untracked, and ignored changes
AND SHALL NOT create a worktree, branch, tag, stash, starting pin, staging path, or resource reservation
AND SHALL NOT switch branches, reset, clean, restore, or otherwise alter files, the index, refs, or `.git` configuration, including Git's local exclude file
AND SHALL NOT claim ownership of the checkout, so that creation cancellation, failure, retry, and recovery and the Close operation leave the directory exactly as found
AND SHALL attach no hidden `GitRepository` to the conversation's work scope, deriving Git-aware features from the working directory
AND SHALL give the conversation its own work scope, so that several such conversations, and managed conversations of the same repository, coexist and close independently.

WHEN a request chooses `use_this_checkout` for a directory that is not inside a Git checkout
THE SYSTEM SHALL reject the request explicitly rather than create an ordinary Direct conversation or a worktree.

WHEN the web creation form shows a directory known to be a Git checkout
THE SYSTEM SHALL offer the two choices labelled "Create a managed worktree" (selected by default) and "Use this checkout"
AND SHALL state beside "Use this checkout" that other tools can edit these same files and that sharing a checkout does not coordinate simultaneous writes
AND SHALL NOT offer the choice for a directory that is not a Git checkout or whose Git status is unknown.

The trusted gateway Direct/no-repository intent of REQ-PROJ-001 and ordinary non-Git Direct creation are unchanged by this choice.

**Rationale:** Developers who collaborate with several agents in one checkout need Phoenix to join it without copying changes elsewhere. An explicit, durable, per-request choice keeps the managed default and every earlier request meaning what they did, and ownership stays with whoever created the files.

---

### REQ-CCR-001: Durable Acceptance

WHEN a structurally valid creation request is accepted
THE SYSTEM SHALL atomically persist exactly one durable creation job identity for that request, its complete creation intent, and any stable replay handle before acknowledging acceptance
AND SHALL NOT publish a user-visible ready conversation, transcript row, attached `WorkScope`, objective, navigation side effect, or initial message until the creation job reaches one whole publishable outcome
AND filesystem, Git, attachment finalization, runtime bootstrap, and any queued post-publication work SHALL occur after acceptance
AND the acceptance acknowledgement SHALL return the durable request identity and reserved ProductConversation identity without waiting for that after-acceptance work to complete

WHEN acceptance is acknowledged before publication
THE SYSTEM SHALL expose the exact durable request's progress and recovery outcome by request identity
AND the client SHALL remain on a creation or recovery surface until that exact request publishes atomically, fails, or is cancelled
AND SHALL navigate to the conversation route only after observing atomic publication

WHEN public exact-request status observes a retained creation whose published product or original transcript is absent
THE SYSTEM SHALL report the original request identity, reserved product identity, and original transcript identity as a historical publication without a live route or mutating recovery action
AND SHALL distinguish this retained outcome from a request identity that was never accepted
AND the client SHALL stop polling without navigating, reposting, or retrying that request, while allowing explicit local release of the observation without deleting the server record.

WHEN the same request is retried with the same request identifier and the same creation intent
THE SYSTEM SHALL replay the original acceptance result rather than creating a second job

WHEN the same request identifier is reused with different creation intent
THE SYSTEM SHALL reject the reuse as a conflict rather than silently retargeting the accepted job

A created ordinary ProductConversation SHALL begin in Open state only when publication succeeds. The lifecycle-free Coordinator SHALL preserve its Coordinator identity when its singleton aggregate is created on demand and SHALL NOT receive Open/History state. Moving an ordinary ProductConversation to History is the Close action owned by the conversation lifecycle; provisioning, retries, cancellation, and deletion SHALL NOT invent a parallel lifecycle label.

### REQ-CCR-002: Exclusive Provisioning Authority

WHEN a worker begins or resumes provisioning
THE SYSTEM SHALL grant that worker one time-bounded creation claim with a monotonically increasing generation
AND every authoritative provisioning update SHALL require the current claim and generation
AND the durable job identity SHALL remain the request identifier accepted under REQ-CCR-001 rather than a later worker-local token

WHEN a worker reports a result after losing its claim
THE SYSTEM SHALL reject the result without changing job, conversation publication, message publication, pin selection, or resource ownership state

WHEN a worker checkpoints a provisioning stage
THE SYSTEM SHALL require a live matching claim using a current microsecond clock sample taken by the persistence layer after acquiring write authority
AND SHALL allow an unchanged same-stage checkpoint or the exact next stage in this order: `validate_intent`, `resolve_repository`, `resolve_starting_pin`, `materialize_worktree`, `finalize_attachments`, `commit_metadata`, `bootstrap_initial_turn`, `finalize_publication`
AND SHALL reject stage skips, regressions, and transitions whose clock sample precedes the stored stage timestamp
AND SHALL preserve the stored timestamp for an idempotent same-stage checkpoint
AND SHALL advance through no-op stages for direct, non-Git creation rather than skipping them
AND SHALL retain the recorded stage when a replacement worker revisits earlier phases for reconciliation

WHEN creation metadata is published
THE SYSTEM SHALL require `commit_metadata` as the predecessor and atomically advance to `bootstrap_initial_turn`

WHEN objective delivery completes creation
THE SYSTEM SHALL require `bootstrap_initial_turn` as the predecessor and atomically advance to `finalize_publication`

THE SYSTEM SHALL reserve those two transitions for their publication and completion transactions rather than an independent stage checkpoint

### REQ-CCR-003: Crash Reconciliation

WHEN a creation claim expires during an external operation
THE SYSTEM SHALL fence that generation from further authoritative updates
AND a replacement worker SHALL inspect observed external state before resuming, adopting, conflicting, or cleaning the operation

THE SYSTEM SHALL NOT infer that an external operation failed merely because its acknowledgement was not persisted
AND SHALL preserve ambiguity when external ownership or cleanup safety cannot be proven exactly

### REQ-CCR-004: Bounded Retry

WHEN provisioning fails for a transient reason
THE SYSTEM SHALL durably schedule no more than four total attempts using delays of 2 seconds, 10 seconds, and 30 seconds between subsequent attempts

WHEN the retry budget is exhausted
THE SYSTEM SHALL preserve a failed conversation record with the original creation intent and final error

WHEN provisioning fails for a permanent reason
THE SYSTEM SHALL preserve the failed conversation without an automatic retry

### REQ-CCR-005: Repository Mutation Serialization

WHEN creation mutates Git refs or worktrees
THE SYSTEM SHALL serialize mutation by canonical repository identity across live Phoenix processes
AND cleanup SHALL remove only resources whose durable ownership still belongs to the cleanup operation
AND deterministic staging paths beneath the repository's `.phoenix/worktrees` namespace SHALL be a Phoenix-private resource namespace whose Phoenix writers serialize through the repository mutation lock
AND cleanup ownership checks SHALL protect against stale Phoenix operations and observed identity mismatch within that namespace, while hostile same-user filesystem mutation outside Phoenix writers is not part of the automatic-cleanup threat model
AND SHALL enter an explicit non-destructive ambiguous cleanup outcome when ownership, equivalence, or safety cannot be proven exactly

ADR-043 records the private staging namespace and automatic-cleanup threat boundary for this requirement.

### REQ-CCR-005A: Immutable Starting Pin Selection

WHEN Git-backed creation resolves its starting commit under REQ-PROJ-022
THE SYSTEM SHALL persist exactly one immutable starting pin for that accepted creation job
AND SHALL use the exact OID produced by either the freshly fetched authoritative `origin` default branch or local `refs/heads/main` when no `origin` exists
AND SHALL treat any inability to produce that exact OID as explicit retryable creation-job failure rather than as an unresolved success outcome or fallback selection
AND SHALL treat that pin as immutable across retries, claim replacement, runtime bootstrap, publication, and later conversation lifecycle operations
AND SHALL allow later repository operations to move the worktree independently without rewriting the recorded creation pin

**Rationale:** Creation needs one truthful starting-point fact. The pin records where the conversation began; it is not a branch-ownership claim and it does not get recomputed after acceptance.

---

### REQ-CCR-006: First-Class Runtime Bootstrap

WHEN provisioning needs to queue objective or navigation work after successful publication
THE SYSTEM SHALL transition directly from provisioning into the normal conversation lifecycle through an idempotent bootstrap operation
AND SHALL queue that requested follow-on work only after the ProductConversation and attached usable `WorkScope` are published
AND the system SHALL NOT temporarily publish a partial or idle conversation solely to initialize a runtime

### REQ-CCR-006A: Atomic Publication

WHEN creation reaches a publishable success outcome
THE SYSTEM SHALL publish the ProductConversation, transcript state, attached usable `WorkScope`, and immutable starting pin as one atomic user-visible outcome after worktree materialization succeeds
AND SHALL queue any requested objective or navigation work only after that publication boundary when the user flow says to queue it after creation
AND SHALL NOT expose an earlier staged, partial, unresolved-shell, or early-publication state on normal user-facing surfaces
AND SHALL NOT perform creation-time file expansion or creation-time skill expansion as part of that publication transaction

WHEN publication cannot commit all required creation facts together
THE SYSTEM SHALL leave the job non-ready and retryable or failed according to the ordinary creation policy rather than publishing a partial conversation

**Rationale:** Users can recover from a failed creation, but they should never see a conversation that claims to exist before its starting state is whole.

---

### REQ-CCR-007: Cancellation

WHEN a user cancels an accepted, claimed, retry-scheduled, or `delivery_pending` creation before durable objective acceptance
THE SYSTEM SHALL immediately revoke the active generation
AND SHALL preserve a visible cancelled creation record with its original creation intent
AND SHALL reconcile owned resources asynchronously, including removing the exactly owned hidden staged ProductConversation, transcript, and attached `WorkScope` aggregate without publishing it
AND SHALL preserve selected working-directory segments whose exclusive Phoenix ownership cannot be proven

WHEN cancellation races objective enqueue for a `delivery_pending` creation
THE SYSTEM SHALL linearize cancellation and durable objective acceptance atomically under the same persistence write authority
AND, if cancellation commits first, SHALL reject the revoked delivery claim without persisting an objective acceptance receipt or queued objective
AND, if durable objective acceptance commits first, SHALL reject creation cancellation without revoking the claim or removing the aggregate, even if completion has not yet marked the creation ready or the queue has already drained

THE SYSTEM SHALL NOT allow creation cancellation after durable objective acceptance
AND SHALL leave subsequent lifecycle actions to the ordinary conversation lifecycle

WHEN reconciliation completes successfully after cancellation
THE SYSTEM SHALL offer Start over and Delete for the cancelled record

### REQ-CCR-008: Deletion During Creation

WHEN a user deletes a non-ready creation record
THE SYSTEM SHALL immediately omit it from normal user-facing conversation surfaces
AND SHALL retain an internal deletion-pending record until owned resources are safely reconciled or explicit ambiguity is recorded
AND SHALL physically delete the record only after reconciliation succeeds

### REQ-CCR-009: Durable Scheduling

WHEN an accepted job, retry deadline, or expired lease becomes eligible
THE SYSTEM SHALL make it discoverable without requiring another conversation request or process restart

### REQ-CCR-010: Deterministic Verification

WHEN the creation protocol is verified
THE SYSTEM SHALL exercise generated operation schedules containing concurrent claims, lease expiry, late results, crashes, retries, cancellation, deletion, immutable pin selection, atomic publication, and ambiguous external-effect completion
AND SHALL check lifecycle and ownership invariants after every generated operation
AND SHALL retain minimized failing schedules as deterministic regressions

### REQ-CCR-012: Provisioning-Stage Migration Preserves Durable Evidence

WHEN a forward migration adds provisioning-stage fields to product creation rows that lack them
THE SYSTEM SHALL preserve the rows, request and product identities, accepted intent, status, claims, pins, and staging facts
AND SHALL derive `provisioning_stage` from durable row evidence in this precedence order:

1. `published` status maps to `finalize_publication`.
2. `delivery_pending` or `delivery_failed` status maps to `bootstrap_initial_turn`.
3. A non-null staging path maps to `materialize_worktree`.
4. A non-null exact checkout pin maps to `resolve_starting_pin`.
5. All remaining rows map to `validate_intent`.

THE SYSTEM SHALL copy each row's `updated_at_unix_micros` into `stage_updated_at_unix_micros` without substituting migration time
AND SHALL treat a backfilled stage as the phase justified by that evidence, not as proof that an unacknowledged external effect completed
AND SHALL retain claim-fenced reconciliation and sequential advancement when work resumes
AND SHALL NOT infer additional completed phases from repository state, error text, or elapsed time

This forward transformation grants no downgrade, mixed-version writer, or live database replacement guarantee beyond [the compatibility requirements](../compatibility/requirements.md).

### REQ-CCR-013: Coordinator Creation Preserves Intent and Provenance

WHEN the current Global Coordinator requests an ordinary conversation through its dedicated creation capability
THE SYSTEM SHALL use the shared durable creation acceptance and reconciliation path with one canonical request identity and an explicit submit-objective start intent
AND SHALL accept only nonblank objective text, an existing absolute directory, and validated supported model, effort, and language choices
AND SHALL NOT accept attachments, caller-authored origin metadata, filesystem references, or skill expansion as part of this capability.

THE dedicated creation capability SHALL advertise one required operation request whose branches contain only their own fields: `options` accepts optional `cwd`, `read` requires `request_id`, and `create` requires `request_id`, `cwd`, `objective`, and `start=submit_objective` with optional model, effort, language, and workspace selections
AND SHALL reject unknown and cross-operation fields before durable creation admission
AND SHALL return operation-specific corrective guidance without echoing supplied objective text or filesystem paths when the request shape is malformed.

WHEN the Coordinator discovers project directory options
THE SYSTEM SHALL return only existing, normalized directories satisfying creation's directory floor
AND SHALL apply its result bound and truncation indicator to usable options rather than stale persisted candidates.

THE SYSTEM SHALL persist the executing product, transcript, assistant message, and tool-use identities as internal-conversation provenance
AND SHALL deliver Coordinator objective text literally as agent-authored input rather than user-authored input
AND SHALL retain the first accepted provenance on an identical retry while allowing a fresh source-call locator from the same authorized source
AND SHALL reject reuse of a request identity for a different intent rather than reserve another conversation.

Creation intent SHALL include the workspace choice of REQ-PROJ-030. Omitted workspace SHALL mean `managed_worktree`, not the choice stored by an earlier request, so a retry that omits or changes the choice SHALL conflict.

Creation intent SHALL identify the accepted effective model and language choices, not whether those request fields were explicit or omitted.
On first acceptance, omitted model and language SHALL resolve to the acceptance-time defaults.
On retry, omitted model and language SHALL reconcile to the accepted choices, an explicit matching choice SHALL replay, and an explicit different choice SHALL conflict.
Omitted effort SHALL remain a native execution selection distinct from every explicit effort level, including when the native default has that same level.
Retries SHALL NOT reevaluate the accepted choices against changed defaults.

WHEN the Coordinator reconciles an uncertain creation result
THE SYSTEM SHALL return the original durable request and product identities and observed creation status
AND SHALL distinguish acceptance from publication, objective delivery, runtime execution, and completion
AND SHALL derive the complete native readback, including publication identity, route, and execution evidence, from one persistence snapshot that also validates the current Coordinator's authority
AND SHALL NOT implicitly cancel, restart, or repeat an intentional creation under a new identity.

When the current Global Coordinator selects a remote instance for this capability under [Federation REQ-FED-021–024](../federation/requirements.md), option discovery and creation SHALL use that destination's directory and model capabilities. The request SHALL preserve the local native creation intent—request UUID, destination-scoped directory, literal objective, model, effort, language, and submit-objective start intent—while the remote destination revalidates every choice and runs the same shared durable creation acceptance and reconciliation path as its local native invocation. Remote success SHALL mean durable acceptance only; it SHALL NOT claim publication, objective delivery, execution, or completion. Omitted or exact `"local"` selection SHALL invoke the local shared application action directly. A selected remote failure SHALL NOT invoke a local or alternate destination path.

The source SHALL derive the exact source product, transcript, assistant message, and tool-use identities from trusted execution context, and the authenticated peer SHALL supply source instance identity. The destination SHALL persist that peer-qualified provenance without treating foreign source identities as destination-local rows. Retries retain the durable request identity, destination, immutable accepted intent, and original accepted provenance; they SHALL NOT create a second ProductConversation or reattribute the acceptance.

WHEN the published product or its original transcript is deleted
THE SYSTEM SHALL retain the accepted request identity, immutable intent identity, first source provenance, reserved product identity, and original publication identity
AND SHALL reconcile an identical retry to that historical acceptance rather than create another product or repeat work
AND SHALL reject changed-intent reuse of that request identity
AND SHALL expose the original publication as historical without a live route, even when the product survives through a successor transcript
AND SHALL NOT claim, renew, deliver, complete, retry, recover, or schedule reconciliation deadlines for delivery to the missing original transcript, including through an already-held claim
AND SHALL report only exact retained terminal execution evidence, or unavailable execution when that evidence is absent, without retargeting the original objective to a successor.

THE SYSTEM SHALL preserve public user API, historical, and Slack gateway origin decoding and objective-delivery behavior independently of the Coordinator's literal-input policy.


### REQ-CCR-014: Operation-Owned Initial Execution Evidence

WHEN the exact accepted initial objective settles as completed, failed, or cancelled
THE SYSTEM SHALL atomically retain its first terminal outcome with consumption of that objective's execution occurrence, independently of watch registration and notification delivery
AND SHALL bind the receipt to the accepted request and its original published transcript, preserve an actual failure reason, and retain it across process restart and target deletion
AND SHALL carry that exact objective failure reason through native status readback, separately from provisioning failure, before and after target deletion
AND SHALL represent native initial execution as a status-tagged outcome whose failed variant requires the retained reason, rather than construct a failed read model that omits it
AND SHALL apply the same contract to captured initial objectives settled by a direct turn.

WHEN operation-specific evidence is absent
THE SYSTEM SHALL report initial execution as unavailable rather than infer a terminal outcome from publication, an unrelated later turn, the transcript's latest state, or a successor
AND SHALL NOT treat retained evidence as authority for execution, recovery, or retargeting.

### REQ-CCR-015: Creation Image Payload Lifetime

WHILE any transcript of the published product exists
THE SYSTEM SHALL retain the accepted creation-request image delivery payloads without changing their bytes.

WHEN the product's last transcript is hard-deleted
THE SYSTEM SHALL atomically retire those delivery payloads while retaining historical creation status, original identities, provenance, and bounded ordered image replay identity
AND SHALL NOT retire payloads when only the original transcript is deleted with a surviving continuation.

WHERE delivery payloads are retired
THE SYSTEM SHALL reconcile identical request retry to the retained original receipt and conflict on a changed image count, order, media type, or exact accepted data
AND SHALL retain each image's ordinal, media type, and SHA-256 digest of the exact accepted UTF-8 data string, not its payload
AND SHALL structurally distinguish retired payloads from an originally empty image list and from missing or partially corrupted live delivery data
AND SHALL fail on live payload corruption rather than silently substitute empty intent
AND SHALL NOT bootstrap, reserve resources, enqueue an objective, or retarget a successor during replay.

WHEN upgrading stored creation receipts
THE SYSTEM SHALL atomically derive replay identity from retained payloads before retiring payloads whose published product no longer exists
AND SHALL NOT fabricate erased execution outcomes.

This payload lifetime concerns creation-request delivery copies only, not independent transcript attachments.


### REQ-CCR-016: Private Project Composition Installation and Cleanup

WHEN Phoenix starts the instance-owned Project composition capability
THE SYSTEM SHALL reserve the exact runtime-home `owned-project-workspaces-v2` parent path durably before creating that directory, then persist its observed physical identity before making the parent available to new compositions

AND SHALL generate new multi-root plans beneath `owned-project-workspaces-v2`

AND SHALL permit the legacy `owned-project-workspaces` parent only when replaying or cleaning up an exact persisted composition authority, never by adopting it or using it for a legacy plan without that authority
AND SHALL verify the same path and physical identity on subsequent starts
AND SHALL fail closed on an existing unreserved directory, an incomplete reservation, a path mismatch, or changed physical identity
AND, if bootstrap succeeds, SHALL verify the reserved path and persisted physical identity before making the parent available to new compositions
AND, if bootstrap fails, SHALL log the failure, continue unrelated Phoenix startup and legacy/single-root creation, and refuse new compositions that require the unavailable parent
AND MAY continue recovery or cancellation of an existing composition only from its own persisted authority and verified recorded parent identity; startup bootstrap failure SHALL NOT authorize adopting, recreating, or relocating that authority.

WHEN this creation requires a multi-root Project composition
THE SYSTEM SHALL require every managed root's exact checkout path to be distinct from that root's exact persisted exposure-link path
AND SHALL reject a new plan that makes those paths equal before creating or mutating any composition filesystem entry
AND SHALL allow single-root creation without this multi-root path-distinctness restriction
AND, when loading an existing persisted multi-root plan whose managed checkout path equals its exposure-link path, SHALL fail closed before any new filesystem effect while preserving its records, resource reservations, and all filesystem occupants unchanged
AND MAY continue an existing distinct-path legacy composition only under its exact persisted authority and identity checks
AND SHALL stage and install this composition's exact persisted plan only beneath its recorded Phoenix runtime-owned parent, under the exclusive lock keyed to that destination
AND SHALL keep this composition private to its creation and recovery before publication: neither its directory nor a member root SHALL be exposed as a conversation root, child working directory, or published Project root before publication. This rule does not restrict other shared or independently configured workspace roots.

THE SYSTEM SHALL construct and install the composition only while holding the exclusive lock keyed to the exact persisted destination, after revalidating the exact accepted request, plan, parent identity, and live creation claim in an immediate database transaction bound to the worker and held lock
AND SHALL construct each root entry in accepted ordinal order at the stage-relative location mapped from its exact persisted final exposure path, using create-new/no-replace semantics; it SHALL validate that mapping and the complete staged composition before the no-replace install rename and validate the complete composition again at the persisted final exposure paths after the rename
AND SHALL permit safe replay of partially completed construction only by inspecting under the same lock, recognizing each exposure link only from its exact durable receipt and matching link-object identity, and continuing only work not already represented by a receipt; it SHALL leave unknown, replaced, or ambiguous occupants untouched and unresolved
AND SHALL obtain a distinct exact one-shot link-creation authorization in an immediate database transaction under that lock, immediately before each link's filesystem create-new operation; the authorization SHALL bind the live creation claim, worker, lock, accepted request and plan, composition and stage identities, ordinal, exact stage-relative entry path and exact target path, and the already receipted ordered prefix
AND SHALL allow only the worker that obtained that authorization to attempt that one exact link operation and, if it succeeds, to persist its observed link-object identity as the matching durable receipt even if cancellation revokes the live claim after authorization commits
AND SHALL NOT allow that authorization to authorize another link, a retry, replay, installation, readiness, or publication, and SHALL NOT allow a successor or stale worker to use it
AND SHALL fail closed without reissuing authorization, adopting, recreating, unlinking, or deleting when process or I/O failure leaves no durable receipt, whether the link is absent or present; a present link without its durable receipt remains untouched and unresolved, and an absent link after a receipt is durably recorded also remains untouched and unresolved
AND SHALL keep all filesystem inspection and I/O outside database transactions and SHALL NOT hold a database writer transaction across filesystem I/O.

The persisted plan SHALL distinguish a managed root's source identity from its checkout witness: source identity identifies the accepted repository/source, while the exact managed checkout path and observed checkout physical identity witness the managed worktree created for that root. For a shared root, the captured resolved path and its captured physical identity remain the target authority. An exposure entry records the exact persisted composition link path and exact target path; validation SHALL compare the link object itself without following it, and SHALL directly inspect a target only where the plan authorizes inspection (including the managed checkout witness). Link inspection SHALL NOT be confused with target inspection or traversed target contents.

THE SYSTEM SHALL validate the complete direct-child inventory, marker, entry kinds, exact persisted exposure paths and targets, accepted root count and order, and authorized current physical identities before declaring the composition usable
AND SHALL reject any missing, extra, reordered, replaced, mismatched, or unverifiable entry or target without adopting or removing the occupant; failure SHALL retain nonempty composition state as unresolved and SHALL NOT publish a partial Project.

WHEN the complete composition and every managed root are usable
THE SYSTEM SHALL publish the ProductConversation, its exact ordered persisted root exposure paths, and complete managed WorkScope ownership registration atomically in one publication transaction that revalidates the immutable accepted workspace and exact live creation claim at its final authorization check
AND SHALL expose no subset of roots or incomplete managed ownership registration before that transaction commits.

WHEN Close is requested for a published multi-root ProductConversation
THE SYSTEM SHALL apply REQ-WL-002 inspection and REQ-WL-002b's ordered stop, move-aside, post-move external-writer check and reinspection, and retirement procedure to every exact managed checkout registered to the attached WorkScopes; ordinary Close SHALL preserve its all-worktrees inspection/blocker semantics and its defined staged move/retry behavior, not impose one indivisible filesystem operation
AND SHALL leave shared roots and their targets unchanged, preserve the published composition directory and unrelated occupants, and SHALL NOT recursively traverse or delete the composition; Close MAY retire only exact managed checkout targets authorized by attached WorkScope ownership and SHALL NOT follow composition links to acquire cleanup authority.

A failed or interrupted composition build or publication SHALL retain its exact durable authority and unresolved physical state for safe retry. A composition retry SHALL take the destination lock before composition-path inspection or mutation, recheck current authority and physical identities, and reconcile only exact authorized partial effects for which durable evidence exists. For exposure links, only a committed receipt authorizes recognition of an existing link; an outstanding or consumed one-shot authorization without a receipt is not replay authority, and neither absence nor presence without a receipt authorizes another attempt or cleanup. A worker that already obtained the exact one-shot authorization may finish its single in-flight create and persist its exact receipt after revocation; revocation bars all further actions by that worker. Retry SHALL NOT reinterpret prior observations as ownership or require rollback of completed safe filesystem steps when rollback cannot be proven safe. An interrupted Close retry SHALL follow REQ-WL-002c from current WorkScope registrations and physical state. Composition cleanup's existing nonempty refusal and cancellation follow-up semantics remain unchanged.


THE SYSTEM SHALL bind staging and installation to the immutable accepted request identity, product conversation identity, persisted plan fingerprint, ownership token, destination, physical parent identity, and the stage identity durably recorded after this invocation creates the stage directory
AND SHALL NOT replace, adopt, relocate, or delete an occupant whose exact persisted identity and owner marker do not match that authority.

WHEN preparing a stage
THE SYSTEM SHALL perform directory creation and durable persistence of the observed physical stage identity as separate steps under the destination lock
AND SHALL NOT treat a directory left by a crash between those steps as an adopted stage or as removable owned state.

WHEN installing
THE SYSTEM SHALL acquire the destination lock before inspecting or changing the stage or destination, validate exact physical identities and ownership evidence, and fail closed on missing or changed required identity, unexpected entries, replaced parent, an unrelated occupied destination, or unavailable safe filesystem operations
AND MAY recognize an exact already-installed destination as successful replay only when its persisted physical identity, exact marker, and expected contents match the immutable authority and no unexpected stage exists simultaneously
AND SHALL authorize each install attempt in one immediate database transaction bound to the current worker and its held destination lock, atomically checking the exact request, product, immutable plan, stage and parent identities, and current live claim, taking its final claim-time sample inside that transaction
AND SHALL perform the no-replace filesystem rename only after that transaction succeeds and outside the transaction
AND SHALL require a successor to reacquire the same lock and independently reauthorize under its own current live claim before any filesystem mutation; the successor MAY inspect the stage or destination under that lock before reauthorization, but SHALL NOT mutate until reauthorization succeeds
AND SHALL recheck claim and accepted workspace state before readiness or publication.

WHEN cancellation revokes a live creation claim before composition authority is persisted
THE SYSTEM SHALL resolve absent authority before acquiring the destination lock
AND SHALL treat the absence of composition authority as proof that composition setup did not begin only because authority creation and cancellation serialize under the live creation claim
AND SHALL perform no composition filesystem inspection or deletion
AND SHALL allow cancellation finalization without composition cleanup completion when no composition authority exists, while preserving resource-reservation and aggregate guards.

Cancellation SHALL revoke the live creation claim immediately; composition cleanup SHALL run as follow-up reconciliation and SHALL NOT delay or reverse cancellation.

WHEN cancellation has persisted composition authority but no stage identity was durably recorded
THE SYSTEM SHALL acquire the destination lock and re-read the exact cleanup authority under the current cleanup claim
AND SHALL verify the exact recorded parent identity and that both the exact stage name and destination name are physically absent
AND SHALL record only the distinct no-stage cleanup completion after that locked absence observation succeeds
AND SHALL NOT infer ownership from a marker or occupant at either name, create a cleanup intent for an uncreated stage, or remove any path
AND SHALL leave any present, replaced, or unverifiable occupant untouched and report cleanup as unresolved.

WHEN cancellation has persisted composition authority and the stage identity was durably recorded
THE SYSTEM SHALL first acquire the same destination lock used by installation, then perform read-only validation of the exact durable authority, physical parent and stage identities, and exact owner marker before creating or refreshing cleanup intent
AND SHALL permit a missing marker or target during validation only when an exact cleanup intent was already durably committed before that observation, and the remaining path/identity checks reveal no replacement or ambiguity
AND SHALL commit or refresh the exact cleanup intent in a live-claim-fenced transaction bound to the held lock only after validation succeeds, then remove only the verified Phoenix-owned empty composition and its exact owner marker using parent-relative operations
AND SHALL persist the exact cleanup intent and durable cleanup completion, but SHALL NOT persist marker-unlinked progress or target absence, which are physical observations
AND SHALL record cleanup completion only after confirming the authorized target is absent
AND SHALL leave unknown, replaced, ambiguous, non-empty, or otherwise unverifiable paths untouched and report cleanup as unresolved.

WHEN no composition authority exists
THE SYSTEM SHALL resolve its absence before acquiring the destination lock
AND SHALL perform no composition filesystem inspection or deletion.

Durable composition cleanup completion records only the outcome of composition cleanup; it SHALL NOT by itself establish that Project or conversation cancellation is complete.

The private directory mode, lock, owner marker, and physical identity checks coordinate Phoenix workers and can detect replacement observed during protocol checks; they are not a security boundary against a hostile process running as the same UID and do not promise atomic safety against uncontrolled same-UID mutations. The composition SHALL NOT claim isolation from such a process, and its links SHALL NOT transfer ownership of linked targets. This requirement does not define root privilege, root-owned staging, or privilege elevation.
