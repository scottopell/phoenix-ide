# Work Lifecycle: Explicit Close for Git-Backed Conversations

## User Story

As a developer using PhoenixIDE, I need one explicit way to close a Git-backed conversation so that I can retire finished or discarded work without Phoenix unexpectedly mutating branches, pull requests, or other repository state I still own, and without Phoenix deleting anything it cannot reconstruct.

As an agent working in a Phoenix conversation, I need to be able to close my own conversation when my work is done, learn exactly what prevents it when it cannot close, clean that up, and close again.

## Scope

This spec governs the product-facing **Close conversation** operation for Git-backed conversations and the WorkScope retirement it performs.

It owns:

- who may request Close and what a repeated request returns;
- the inspection that decides whether retirement may proceed, and the exact blocker inventory it reports;
- the retirement sequence for the conversation's registered WorkScope resources and worktree, including the move-aside step that closes the inspection/deletion race;
- the rule that a retry is simply another Close, and how interruption and restart leave state for that next Close;
- the requirement that Close never mutates repository refs or pull requests and creates no recovery artifacts;
- the advisory use of PR state to guide the user toward closing when work appears shipped.

It does **not** own:

- conversation-state legality and the Open/History lifecycle itself — bedrock owns those authorities;
- PR feedback freshness, explicit active-PR targeting, auto-fix, and remediation context — the `pr-association` spec;
- UI placement, wording variants, or action-bar composition — the `work-actions-bar` spec owns those concerns.

Compatibility adapters for `abandon` and `mark_merged` SHALL map those inputs into the one Close operation and SHALL NOT expose them as writable lifecycle choices.

---

## Requirements

### REQ-WL-001: Close Is the Only User-Facing Terminal Action for Git-Backed Conversations

WHEN the user chooses to end a Git-backed conversation's active work
THE SYSTEM SHALL expose **Close conversation** as the only ordinary lifecycle action
AND SHALL move the conversation to read-only History only through that Close operation

WHEN legacy clients, stored intents, or migration adapters still reference `abandon` or `mark_merged`
THE SYSTEM SHALL treat those values only as deprecated compatibility inputs
AND SHALL require them to execute the same Close operation
AND SHALL NOT expose those deprecated verbs as current writable lifecycle choices in ordinary product surfaces

**Rationale:** The user-facing distinction between "abandoned" and "merged" conflated repository interpretation with lifecycle. The durable product truth is simpler: the conversation is either still Open or it was closed into History.

---

### REQ-WL-002: Inspection Names Everything Close Cannot Reconstruct

WHEN Close runs for a ProductConversation
THE SYSTEM SHALL inspect the worktree of every attached `WorkScope` that owns a Git-backed worktree, from current state, on every Close request
AND SHALL treat as a blocker any content or commit that deleting the worktree would lose: staged and unstaged tracked changes, conflicted or unmerged paths, untracked paths, ignored paths (including build output), dirty or untracked state in initialized submodules, and a HEAD or detached commit not reachable from any ref under `refs/heads/*`, `refs/remotes/*`, `refs/tags/*`, or `refs/stash`
AND SHALL treat LFS-tracked edits as ordinary tracked changes
AND SHALL treat local branches, remote-tracking branches, tags, and stash entries as durable refs rather than loss
AND SHALL scope nested-repository inspection to declared submodules

THE SYSTEM SHALL NOT infer permission to discard ignored or build content from `.gitignore`, its absence, or any other repository metadata
AND SHALL NOT provide a discard, force, salvage, or cleanup option inside Close

WHEN inspection of a worktree cannot be completed or its identity is uncertain
THE SYSTEM SHALL treat that as a blocker naming the worktree and the reason, rather than as a clean result

WHEN a ProductConversation has no attached `WorkScope` that owns a Git-backed worktree
THE SYSTEM SHALL skip worktree-content inspection
AND SHALL still retire every other resource registered to its attached WorkScopes

**Rationale:** Phoenix owns the disposable environment, not repository history. Close may delete only what can be reconstructed from durable refs. Anything else is the owner's to keep or remove deliberately, and that deliberate removal happens outside Close.

---

### REQ-WL-002a: A Blocked Close Reports Every Blocker at Once and Has No Effects

WHEN inspection finds one or more blockers
THE SYSTEM SHALL return a blocked result to the caller without stopping any process, moving or deleting any resource, or changing the conversation's lifecycle
AND SHALL include every blocker across every attached WorkScope in that one result, not only the first found
AND SHALL identify each blocker by WorkScope, category, and path or commit
AND SHALL report ignored and untracked content by its ignored or untracked root, the outermost path that is itself ignored or untracked (such as `target/` or `ui/node_modules/`), with entry counts and total size, rather than listing every file beneath it or naming a tracked parent directory such as `ui/`
AND SHALL list, separately from the blockers, the conversation's owned processes that are still running, marked as processes Close will stop once the blockers are cleared

**Rationale:** One complete inventory lets the agent or user clear everything in one round. Listing running owned processes lets them stop a process, such as a build, that would otherwise recreate content they are about to delete. Because a blocked Close does nothing, trying Close early is free.

---

### REQ-WL-002b: Retirement Stops Owned Processes, Moves the Worktree Aside, Rechecks, Then Deletes

WHEN inspection finds no blockers
THE SYSTEM SHALL, in order:
1. stop the conversation's owned process resources (Bash and process groups, tmux, PTY and terminal sessions, browser sessions, and equivalent execution resources registered to its WorkScopes), excluding the tool call that requested Close;
2. rename each worktree to a Phoenix-private retirement path on the same filesystem;
3. check each moved worktree for external writers (REQ-WL-002e) and re-inspect its content under REQ-WL-002;
4. delete each moved worktree and its Git worktree registration, retire the remaining WorkScope-registered resources, and move the conversation to History.

WHEN step 3 finds a blocker for any worktree
THE SYSTEM SHALL rename that worktree back to its original path
AND SHALL return a blocked result under REQ-WL-002a
AND SHALL leave stopped processes stopped and the conversation Open
AND SHALL NOT delete any worktree in that Close

WHEN a worktree cannot be renamed back because its original path is occupied
THE SYSTEM SHALL leave it at the retirement path
AND SHALL name both locations in the blocked result
AND SHALL NOT delete either

THE SYSTEM SHALL act only on resources registered to the conversation's attached WorkScopes, identified by their exact registered identities
AND SHALL leave untouched, and report, any resource it cannot confidently identify as registered to those WorkScopes

THE SYSTEM SHALL treat transcript rows and subordinate execution conversations of the same ProductConversation as participants in that one aggregate
AND SHALL NOT let them independently own, veto, or delay retirement of the aggregate's WorkScopes

THE SYSTEM SHALL NOT create a branch, tag, commit, stash, patch, diff snapshot, or other recovery artifact
AND SHALL leave every branch, tag, stash, remote-tracking ref, and pull request untouched
AND SHALL NOT create, rename, move, fast-forward, merge, delete, push, close, or retarget any branch or pull request as a side effect of Close

**Rationale:** Inspecting and then deleting in place leaves a window in which anything written after inspection is deleted. Renaming the worktree first removes it from its original path, so nothing can reach it by path any more. The only writers left are processes already holding a handle inside it, which the post-move check targets, and the re-inspection then sees the content that will actually be deleted.

---

### REQ-WL-002c: A Retry Is Another Close

WHEN Close is requested again after a blocked or interrupted Close
THE SYSTEM SHALL run the complete Close operation again from current state
AND SHALL NOT require a separate retry action, approval, or evidence that an earlier failure was resolved
AND SHALL NOT retain or consult the plan, inventory, or partial progress of an earlier Close as authority

WHEN a Close request finds a worktree of its WorkScope at that WorkScope's retirement path
THE SYSTEM SHALL treat the copy at the retirement path as that worktree and continue from step 3 of REQ-WL-002b

WHEN a registered worktree is missing from both its original path and its retirement path
THE SYSTEM SHALL check that the registered HEAD commit is reachable under REQ-WL-002 from the repository's refs
AND SHALL remove the stale Git worktree registration and continue retirement when it is
AND SHALL report a blocker naming the commit when it is not

WHEN a registered worktree is missing from both its original path and its retirement path
AND its owning repository directory under Phoenix's worktree layout (`<repo>/.phoenix/worktrees/<name>`) is also absent from disk (`NotFound`)
THE SYSTEM SHALL treat the worktree and its Git worktree registration as already gone and continue retirement

WHEN a registered worktree is missing from both paths
AND its path is not under Phoenix's worktree layout, or its owning repository directory still exists on disk and cannot be resolved as a Git repository or common Git directory root, or inspecting the worktree path or registration fails with an error other than `NotFound`
THE SYSTEM SHALL treat that as an incomplete-inspection blocker rather than as absence

WHEN Stop is requested for a Close before it renames any worktree
THE SYSTEM SHALL end that Close with no further effect

WHEN Stop is requested after a Close has renamed a worktree
THE SYSTEM SHALL let that Close run to completion or to its blocked result, bounded by its deadline, before Stop takes effect

WHEN Phoenix starts
THE SYSTEM SHALL perform no Close effects
AND SHALL leave any worktree found at a retirement path for the next Close request

THE SYSTEM SHALL keep no per-attempt Close record: attempts, runs, inspections, losses, retirement evidence, cleanup plans and cleanup failures are not retained, and data recorded for them is retired without conversion
AND SHALL NOT track or delete an on-disk quarantine directory left by such a record

**Rationale:** Every Close effect is idempotent: stopping a stopped process, retiring an absent tmux server and deleting an absent directory are no-ops. A Close that always starts from current state therefore cannot repeat a completed effect, without any record of which effects completed.

---

### REQ-WL-002d: Durable Tmux Instance Authority

WHEN Phoenix creates a tmux server for a `WorkScope`
THE SYSTEM SHALL allocate a Phoenix-controlled server token before server creation
AND SHALL record the server's socket path and token as its durable identity

WHEN Close retires a tmux server
THE SYSTEM SHALL stop it only when its recorded socket path and token prove the same server is live
AND SHALL treat a socket path alone as insufficient authority

WHEN the recorded identity proves the server is absent and a different server owns the reused socket path
THE SYSTEM SHALL leave the different server untouched and treat the recorded server as retired

WHEN Phoenix cannot prove the recorded tmux identity
THE SYSTEM SHALL leave the server untouched and report it in a blocked result

**Rationale:** tmux is intentionally process-persistent, so it needs a restart-stable identity. Ordinary execution resources belong to one Phoenix process epoch and are stopped through their live ownership.

---

### REQ-WL-002e: External Writers Block Retirement Only on Positive Evidence

WHEN Close checks a moved worktree for external writers
THE SYSTEM SHALL treat a process outside the conversation's owned resources as a blocker only on positive evidence that it holds write authority inside the moved worktree
AND SHALL report that blocker with the process ID, executable when observable, and matched path

THE SYSTEM SHALL treat as write authority: a directory descriptor or process working directory inside the worktree, a writable regular-file descriptor inside it, or a writable shared mapping of a file inside it

WHEN a process cannot be fully inspected
THE SYSTEM SHALL NOT treat that alone as a blocker
AND SHALL log the inspection gap at `debug` level or above

THE SYSTEM SHALL NOT terminate an external process

**Rationale:** By this step the worktree is no longer reachable by path and the conversation's own processes are stopped. The remaining risk is a process outside Phoenix that already holds a handle inside the tree. Blocking on positive evidence covers the realistic case, such as a terminal sitting in the worktree. Blocking on every process that cannot be inspected would make Close fail on ordinary background agents that deny inspection. A write by an undetected external handle between re-inspection and deletion can be lost; that residual is accepted.

---

### REQ-WL-002f: Callers and Repeated Requests

THE SYSTEM SHALL expose one native `close_conversation` operation for Close
AND SHALL accept a Close request for a ProductConversation from that conversation's own agent, from its parent conversation or Coordinator, and from the user
AND SHALL NOT accept a Close request for a ProductConversation from a subordinate execution conversation of that same aggregate

WHEN a conversation's own agent requests Close and Close succeeds
THE SYSTEM SHALL deliver the success result as the final result of the calling turn
AND SHALL run no further tool calls in that conversation

WHEN a conversation's own agent requests Close in the same response as any other tool call
THE SYSTEM SHALL run none of that response's tool calls
AND SHALL return an error to each call telling the agent to request Close alone

WHEN a conversation's own agent requests Close and Close is blocked
THE SYSTEM SHALL deliver the blocked result as the tool result
AND SHALL let the conversation continue normally

WHEN Close is requested while a participant of the aggregate other than the requesting transcript has a running turn
THE SYSTEM SHALL treat that running turn as a blocker naming the participant
AND SHALL NOT stop or cancel it as part of Close
AND SHALL NOT treat a turn still recorded against a terminal participant as running

WHEN the user requests Close for a conversation whose latest turn is running
THE SYSTEM SHALL tell the user that the running work will be stopped
AND SHALL stop that turn before running Close

WHEN Close is requested for a ProductConversation already in History
THE SYSTEM SHALL return an "already closed" result without effect

WHEN two Close requests for the same ProductConversation overlap
THE SYSTEM SHALL run at most one at a time
AND SHALL run the later request after the earlier one finishes, which returns "already closed" if the earlier one succeeded

**Rationale:** Close needs no retained operation identity: the conversation's lifecycle state is enough to make a repeated or lost-response request safe.

---

### REQ-WL-002g: Closing a Shared-Checkout Conversation Releases Nothing Git-Owned

WHEN the conversation was created with `use_this_checkout` under [conversation-creation REQ-PROJ-030](../conversation-creation/requirements.md)
THE SYSTEM SHALL treat its work scope as owning no worktree
AND Close SHALL stop the conversation's owned process resources, retire its work scope resources, and move it to History
AND SHALL NOT rename, delete, reset, clean, or otherwise alter the checkout, its worktrees, refs, index, or files
AND SHALL leave other conversations that share the directory, and managed conversations of the same repository, open and unaffected.

---

### REQ-PROJ-028a: A Missing Registered Worktree Stays Open Until Close

WHEN Phoenix restarts and the latest Open row of a Git-backed `ProductConversation` has a registered attached `WorkScope` worktree whose path is missing or inaccessible on disk
THE SYSTEM SHALL keep the owning `ProductConversation` Open
AND SHALL show the condition on the conversation
AND SHALL settle as failed, together with marking that row terminal, any turn the row still owns
AND SHALL NOT fabricate a replacement `WorkScope`, worktree attachment, branch selection, or path continuity

WHEN Close is later requested for that conversation
THE SYSTEM SHALL handle the missing worktree under REQ-WL-002c
AND SHALL treat an inaccessible worktree as a blocker, not as absence

**Rationale:** A missing worktree after restart is a condition for the owner to see and resolve through ordinary Close, not a hidden terminal lifecycle.

---

### REQ-PROJ-WS-001: WorkScope Has One Ordinary ProductConversation Owner

Each persisted `WorkScope` SHALL have exactly one ordinary `ProductConversation` owner through one authoritative writable representation. Work-affine resource ownership SHALL derive from that opaque persisted `work_scope_id`, not from transcript-row IDs, sub-agent IDs, working directories, or worktree paths. Continuation rows and subordinate execution conversations MAY refer to their owning aggregate's `WorkScope`, but SHALL NOT create a separate ownership relation. A distinct ordinary `ProductConversation` SHALL NOT share that `WorkScope`, even when an environment path happens to match. Legacy records that imply multiple or no ordinary owners SHALL be retained as repair input and SHALL NOT confer destructive authority.

---

### REQ-WL-003: Pull Request State Guides Close but Never Triggers It

WHEN a Git-backed conversation has one or more associated pull requests
AND Phoenix can observe their states
THE SYSTEM SHALL use that observed PR state only as advisory guidance on the Close surface

WHEN one associated pull request is confirmed merged
THE SYSTEM SHALL present that fact as a strong signal that the conversation may be ready to close

WHEN associated pull requests are open, draft, failing, pending, closed-unmerged, ambiguous, or unavailable
THE SYSTEM SHALL surface that truthfully without blocking Close solely on PR state

WHEN multiple associated pull requests exist
THE SYSTEM SHALL summarize their mixed states honestly
AND SHALL preserve Close as one product-conversation action rather than one lifecycle per PR

THE SYSTEM SHALL NOT automatically close a conversation because a PR appears merged, closed, missing, or stale
AND SHALL NOT treat PR state as ownership of the conversation lifecycle

**Rationale:** PR state helps the user understand whether work appears shipped, but Phoenix does not observe every repository event with enough authority to close work automatically. Close remains an explicit request.

---

### REQ-WL-004: Close Results Reach the Caller and Watchers

WHEN a Close request returns a success, blocked, or already-closed result
THE SYSTEM SHALL return that result to the requesting caller
AND SHALL record it in the conversation's transcript as a Close outcome message
AND SHALL deliver it to conversations watching that conversation through the ordinary watched-conversation event path

THE SYSTEM SHALL NOT create a separate mandatory notification path, durable failure identity, or delivery outbox for Close results
AND SHALL NOT treat receipt of a blocked result as permission to delete the blockers

**Rationale:** The caller is the party able to act on a blocked result, and watchers already receive conversation events. A blocked result is the state of the worktree at one moment, not a durable failure that needs its own lifecycle.
