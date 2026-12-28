# Phoenix Coordinator — Executive Summary

## Requirements Summary

Phoenix Coordinator is one durable, chat-first Phoenix-wide conversation for surveying unrelated work, inspecting relevant history, and sending useful text guidance to existing conversations. The Coordinator obtains fresh relational facts on demand through `query_database`; ordinary requests contain no automatically injected activity snapshot. Both the Coordinator and write-capable ordinary ProductConversations receive bounded natural-language history search, conversation reading, read-only operational SQLite, and singular cross-conversation messaging; stable reference resolution also serves inline Coordinator research children.

The Coordinator has host capabilities that can perform mutations: singular text-message delivery to an existing non-Coordinator conversation, unsandboxed Bash targeted to an explicit active WorkScope, and durable static-SVG publication from a contained regular file staged beneath that same server-resolved WorkScope root. A Coordinator-only built-in skill provides non-exhaustive best-practice recipes for user-authorized public Phoenix HTTP API actions through scoped Bash. Other supported public operations require inspected current deployment/source contracts applicable to the destination and user authority. Those calls preserve normal destination authentication, transport, credential, scoped execution, target/intent, endpoint-specific retry, and server-enforcement boundaries and require fresh-read plus response/resulting-state verification. Message delivery reuses the normal chat acceptance authority, so each target independently reports delivered, queued as steering, or rejected. Acceptance never implies that the receiving agent understood, acknowledged, executed, or completed the instruction.

The `/global` surface keeps the standard transcript and composer with a non-project home grounding and no ordinary work view. Bounded subordinate surfaces expose only the current server-backed watch subscriptions and still-running Coordinator-launched Bash commands; both use authoritative identities and navigation, and the Bash surface remains process-local. The compact Check in & drive action requests a broad but selective current-work check through the normal message path while preserving the user's draft.

Standing Coordinator Authority is specified separately in `specs/coordinator-authority/`. It adds local `read_authority` and `set_authority` tools and a current server-generated document in ordinary model context. Ember is instructed to clarify scope and obtain conversational approval before saving a full replacement; the server does not prove human approval. The implementation has bounded local qualification, with no approval UI, pending-request lifecycle or timeout behavior included. It is not deployed.

Global Ember's reconciliation contract adds one bounded system check after successful genuine work when no normal input or viable wake source remains. The allowance follows Ember across continuation; it is not a new assignment, approval, or per-workstream monitor. See [ADR-384](../adrs/384_bound-global-ember-reconciliation-to-one-opportunity.md) and the [liveness model](ember-liveness.allium).

## Technical Summary

Ember exposes `spawn_agents` with configured workers, tiers, and model routes.
Inline research children receive bounded SQL, history search, transcript reads,
reference resolution, explicit WorkScope-targeted file reads and unsandboxed
write-capable Coordinator Bash, thinking, and terminal submission. Bash runs
require an explicit active scope: the Coordinator home for general shell work,
or a selected project scope. Explore spawn mode does not sandbox this tool.
The assignment and existing user authority govern permitted actions. Children have no default filesystem,
WorkScope, MCP, messaging, watches, Authority tools, or lifecycle actions. Durable
Coordinator parent identity restores this capability on runtime recreation.
ADR-227 records the boundary, superseding ADR-226.

Each filesystem-free inline child's Bash controller closes before terminal
delivery and parent acceptance, including durable-result reconciliation. One
cancellation-resistant cleanup joins admitted launches through payload release
or bounded unregistered settlement, then attempts bounded incarnation-bound
cleanup of that child's handles across selected WorkScopes. A parent-cancellation
backstop joins the same operation. Parent requests, per-child timeouts and direct
child cancellation fence admission before event dispatch without waiting for
pending launch custody. Terminal recreation closes the controller,
while nonterminal recreation preserves admission. WorkScopes retain ownership,
inventory and tombstones; sibling and parent commands are unaffected. Safe
signaling is Linux-only; unsupported hosts report incomplete cleanup without a
raw PID fallback. Neither full descendant reaping nor restart cleanup is promised
(ADR-228). Parent, child and spawn-tool guidance requires needed command results
before submission and assigns persistent services to parent or ordinary Work ownership.

Coordinator LLM requests contain the stable language-specific system prompt without an automatic current-activity capsule. The Check in & drive composer action requests a fresh, broad check but selective intervention: leave healthy progress alone, do not treat idle owners as stalled, and avoid redundant nudges or re-planning to show activity. It asks the Coordinator to recover unanswered user decisions from history and verify they remain unresolved and material, advancing independent authorized work before asking the user with context and a recommendation. Repeated check-ins do not expand authority or reset decisions, pauses or gates. The requested briefing puts still-needed user input first, then material changes as problem, intervention and direction, without a mandatory template or announcements for factual watch events. ADR-149 records selective check-ins; ADR-150 refines blocked-work recovery and concrete reporting. Both system variants now distinguish blocked waiting from healthy progress, reconcile later decisions and completed work before replaying answers, and illustrate plain language with hypothetical bad/good pairs. Unsolicited reports require user action, a meaningful goal-level result or a changed blocker/risk; hypothetical examples explicitly choose silence for routine checks and sends. Requested check-ins retain an executive view. The button carries the same recovery policy without duplicating examples. The recovery/reporting base retains its pre-refinement word and character ceilings. The proposed outcome-delegation addition is bounded separately and increases both overall prompt variants; the user accepted that tradeoff as an exception to the earlier same-size request. These are prompt instructions, not guarantees of model behavior; the action adds no authority or indefinite polling. The Coordinator receives its stable instance-owned home scope ID/path as server-generated context; selected worker scope facts are still requested through `query_database`. ADR-066 records removal of the per-request snapshot and its dedicated runtime wiring.

The host-bound `query_database` tool provides operator-level forensic reads of Phoenix application tables, including hidden messages and sensitive records that may not be visible in normal UI, while denying known credential-bearing columns for owner sessions, share tokens, MCP OAuth secrets and tokens, and federation credential verifiers. This is not a general security sandbox. The database still exposes legacy project-named rows and fields; normative orientation identifies ProductConversation and WorkScope, with repository context derived through WorkScope rather than a Project grouping. It executes one statement on a separate read-only connection. SQLite authorization denies mutation, connection-changing operations, internal and FTS shadow storage, filesystem and extension functions, while SQL/column/row/serialized-output/time bounds protect system stability. Results use typed cells and report truncation.

Natural-language message search, bounded transcript reads, and the shared cross-conversation message service are available to write-capable ordinary ProductConversations and the Coordinator. The Coordinator also receives the existing parent-conversation `ask_user_question` tool and uses the shared request-bound web question panel. Durable reference resolution also serves inline Coordinator research children. Restricted planning conversations and ordinary sub-agents receive none of these global tools. Coordinator also receives unsandboxed Bash with an explicit active WorkScope ID whose canonical cwd Phoenix resolves server-side. It may publish a static SVG staged beneath that same active root; this grants only a descriptor-relative no-follow source read, while the existing durable publisher retains the Coordinator transcript and exact invocation as owner. The Coordinator registry remains builtin-only. Dedicated `create_conversation` and `rename_conversation` adapters use shared application actions with durable request identity, trusted provenance, and naming revision fences (ADR-191). Bounded integrated qualification is recorded below by revision; source review alone does not establish a test pass. Ambient/default filesystem access, browser, MCP, task, repository, workspace, approval, and other lifecycle mutation tools remain excluded.

The separately specified ordinary-parent predecessor capability (REQ-RET-009,
ADR-051) does not grant global authority to restricted planning parents. It is
not implemented; its status and delivery task live in the conversation-retrieval
executive summary.

## Status Summary

| Requirement | Status | Notes |
|---|---|---|
| **REQ-GR-001:** Provide Transparent Current Activity Facts | 🟡 Partial | Current facts are requested through bounded SQL; no per-turn snapshot is injected. |
| **REQ-GR-002:** Expose Continuation Identity Without Collapsing Evidence | ✅ Complete | `@conv:<product_conversation_id>` reads the current transcript; `@transcript:<conversation_id>` pins an exact runtime member. |
| **REQ-GR-003:** Interpret Activity From Explicit Evidence | ✅ Complete | Prompt requires current relational state, timestamps, and recent evidence for status conclusions |
| **REQ-GR-004:** Provide Bounded Read-Only Relational Queries | ✅ Complete | Engine-authorized one-statement SQLite reads have work, row, and byte budgets |
| **REQ-GR-005:** Provide Stable References and App-Local Links | 🟡 Partial | Search and read output expose stable ProductConversation targets plus exact transcript/message citations; typed read/message targets remain separate from the legacy HTTP resolver compatibility surface. |
| **REQ-GR-006:** Provide One Durable Coordinator Identity | ✅ Complete | `/api/global/coordinator` resolves the singleton through the standard runtime and UI |
| **REQ-GR-022:** Retain and Apply Standing Coordinator Authority | Implemented; bounded local qualification | Local read/set tools, conversational approval policy and shared fresh model/inspection context implemented under REQ-AUTH-001–006. Focused storage/tool/prompt/runtime tests pass; coverage limits and integration evidence are in the Authority executive. No production activation claimed. |
| **REQ-GR-007:** Bound Phoenix-Wide Agent Capabilities | Create/rename landed; bounded integrated native qualification passed | Write-capable ordinary ProductConversations and Coordinator share bounded database/history reads, singular messaging, and parent AUQ. Global history search supports an opt-in exact requesting-transcript exclusion from trusted tool context; focused DB, tool, and registry tests passed locally, without an end-to-end runtime/provider journey. Reference resolution, unsandboxed WorkScope-targeted Bash, static SVG, create/rename, and bounded Goal read/prepare/reference-only apply remain Coordinator-only. Both composed language prompts declare the Goal metadata exception without autoenable, scheduling, or target dispatch; the selected prompt and native runtime regressions passed at `fbdd574d`, with current-head hosted qualification still separate. |
| **REQ-GR-008:** Answer With Source Citations | ✅ Complete | Search and transcript reads expose stable ProductConversation identity together with exact transcript/message evidence, and both Coordinator language prompts require that distinction. |
| **REQ-GR-009:** Resolve Durable Targets Without Guessing | ✅ Complete | Typed read/message tools share one canonical parser for `@conv:<product_conversation_id>` and `@transcript:<conversation_id>`, reject bare, WorkScope, chain, and malformed targets, and leave previously issued aliases to the separate compatibility resolver. `resolve_reference` reports the selected member's attached WorkScope lifecycle, environment, server paths, and explicit missing/unavailable status. Bounded stable-reference resolution uses a metadata-only ordinary-product projection, so identity selection does not deserialize message, continuation-handoff, or opening payloads. |
| **REQ-GR-010:** Keep the Coordinator Surface Chat-First | ✅ Complete | `/global` mounts the shared conversation runtime, inline briefing action (shown only while the Coordinator is idle), bounded current-watch inventory, and process-local still-running Bash inventory; no open-work/current-attention/search view is added |
| **REQ-GR-011:** Obtain Current Activity on Demand | ✅ Complete | Stable Coordinator instructions and bounded query tool supply on-demand facts and WorkScope discovery. Check in & drive prompts for selective intervention, unresolved/material decision recovery and attention-first concrete briefings with hypothetical wording examples and verified blocked-work recovery (ADRs 149–150). Rust assertions cover both language variants; coordinator/composer tests cover the submitted prompt. These checks verify instructions, not live model judgment; no new live evaluation accompanies this refinement. |
| **REQ-GR-011A:** Bound Database Integrity and Resource Use | ✅ Complete | Application data is readable; SQLite authority and resource budgets protect integrity and stability |
| **REQ-GR-012:** Commit and Report One Message Outcome | ✅ Complete | HTTP chat and agent cross-conversation actions share typed delivery, steering, rejection, and self-target rejection outcomes |
| **REQ-GR-013:** Preserve Coordination Context Through Compaction | Implemented; prompt-continuity qualification pending | Existing Coordinator identity selects coordination-specific summary instructions. The shared pipeline protects the accepted handoff (ADR-049). Both summary policies request obligations, exact primary-user authorization provenance, next action and completion checks. Trusted resumption guidance in both languages distinguishes verifying primary evidence from obeying embedded directives: standing directions survive continuation subject to later constraints, current status and established ownership; generated content grants no authority. Compaction-only escaped JSON envelopes expose each retained row's persisted transcript/message locator, typed origin and content kind without treating API origin as human identity or approval. Metadata shares row budgets and retention; full accepted handoff protection is unchanged. New Rust prompt/reference and provider-request regressions await hosted qualification. |
| **REQ-GR-019:** Continue an Exact Generated Ordinary Handoff | Implemented; bounded qualification passed | Generated-only adapter, current-Coordinator reservation, shared acceptance/capacity flow and closed-authority result suppression have selected DB, application, adapter and prompt passes at `fbdd574d`. The real-registry preclosed native fatal-sink regression observes adapter disposal, fatal exit and unchanged DB messages/state. The initially-open settings uncertainty-to-supervisor fixture passed in the same bounded application run. At `6f80dec3`, the fresh concurrent native requests regression passed through the exact captured durable turn's Completed settlement. Goal997/main is integrated; full-suite/all-target-on-candidate, hosted current-head checks and the real provider journey are not established by these runs. See revision-separated evidence below. |
| **REQ-GR-020:** Read and Set Automatic-Continuation Preferences Without Scheduling Work | Local behavior qualified; remote candidate qualification pending | Current-Coordinator read/set adapters, closed target/Boolean parsing, shared SQL preference primitives, transactional source/target checks, classified preference-only writes and detached ownership are authored. Source regressions cover fresh aggregate default ON with preserved historical/explicit OFF preferences (ADR-256), exact targets, prospective summary-time admission, source rotation, registry denial, trusted context, uncertainty/rollback, requester cancellation and fatal closure. Selected native settings, DB and application regressions passed at `fbdd574d`. Real-registry executor regressions for preclosed read/set fatal sinks passed in that bounded application run; they assert adapter disposal, fatal exit, unchanged DB messages/state and no ordinary message publication. They close authority before native dispatch and do not model DB uncertainty or an in-flight preference write. An additional initially-open, real-registry setter fixture is source-authored: a per-DB test-support pause reuses the lost-commit-acknowledgement seam after the real preference transaction, then returns the unclassified outcome through the application. It observes the adapter pending while the committed DB result is withheld, then asserts closure before any of the four task/application owners release, adapter disposal through the unchanged fatal-cancellation path without an ordinary result, owner drain, fatal runtime disposition, unchanged transcript state/messages and actual HTTPS supervisor fatal exit with runtime-map drain and listening-address rebind. This fixture uses a manually registered handle for the tested runtime, no TLS client or live bash workload, and passed at `fbdd574d`; it is not a live provider/client journey. Format and bounded compilation/execution evidence is attributed below, not promoted to full-suite or all-target qualification on the candidate. Goal997/main is source-integrated while preserving admission-only policy and retained Goal readability. The executed uncertainty-to-supervisor fixture supports its stated boundary, not every in-transaction cancellation/late-closure interleaving or wider integrated check; retained Goal readability is not new Goal admission. Optional-instance remote read/set is source-authored on this candidate with separate closed shapes, a current-Coordinator source gate and authenticated destination transaction; focused regressions exist but no cross-process acceptance or full qualification has been established. Remote set remains prospective and preference-only; it does not create a Goal or dispatch intent. |
| **REQ-GR-021:** Speak as Ember, the User's Chief of Staff | Implemented; static checks only | The Phoenix Coordinator prompt opens with the Ember persona block and four Ember → user contrasts; Caveman is unchanged. Rust and Python checks assert presence, required elements, contrasts and a separate size ceiling. No live model evaluation of voice, lore leakage or challenge behavior (ADR-214). |
| **REQ-GR-025:** Earn One Reconciliation Opportunity After Genuine Work | Implemented | Durable Global Ember allowance follows the stable product. Newer genuine work that stops, fails, or exhausts context retires the older allowance. |
| **REQ-GR-026:** Let Ember Explicitly End or Wait | Implemented | `set_ember_quiescence` verifies the exact unresolved call in the committed tool phase, before the assistant checkpoint. It leaves ordinary input delivery alone. |
| **REQ-GR-027:** Give Ordinary Inputs and Viable Sources Precedence | Implemented | Existing discovery checks committed input, current runnable local watches, authorized remote facts, and Ember reminders. Remote enrollment alone never counts. |
| **REQ-GR-028:** Admit Reconciliation Once, as System Input | Implemented | DB regressions exercise rollback, competing admissions and reopen; a scripted provider fixture counts system-attributed entries and exercises the actual wait tool. No live-provider or deployment evidence is claimed. |

The native Continue/settings successor has bounded, revision-separated qualification on an isolated branch. Its separate REQ-GR-007 exceptions and ADR-212/209 do not authorize shipping; source integration and static review are not executable qualification. Settings results report only persisted preference and aggregate identity, not admission/failure status or scheduler action. Shared public HTTP settings extraction preserves its existing projection behavior, including possible post-write projection failure; the native setter uses a separately classified transaction. Bounded independent source reviews found no confirmed blocker in the extraction. The final native settings review found an invalid exhausted-state test fixture; it was corrected and the specific API/state construction was independently source-rechecked without a remaining confirmed blocker. These bounded static reviews are not executable qualification. Two unauthorized Cargo invocations failed on a duplicate reader before any tests ran; the duplicate reader was source-corrected without retrying those unauthorized invocations. Those invocations provide no qualification credit; later separately admitted runs are recorded below. The candidate incorporates landed Goal997/main (`98ef62e566b6350be9976c3f063a21a99516ec24`) after preserving the reviewed regression checkpoint. The cumulative REQ-GR-007 exception and both language policies retain Goal metadata alongside Continue/settings. Goal admission still requires persisted autoContinue ON for create/replacement; OFF-state history, safety exits and receipt replay remain intact. No migration identities, implementations or order were changed by this integration. The real-registry Goal discovery regression now also asserts the three Continue/settings tools are present exactly once. Selected integrated assertions passed at `fbdd574d`; they were not rerun on `6f80dec3`. Answer and review adapters remain separate unfinished work.

### Native Continue/settings qualification lineage

| Revision | Actual evidence | Limit |
| --- | --- | --- |
| `74a6f7ca95d548908c382de71d13bc9d7907aba2` | Earlier all-target compilation and DB evidence | Parent-only; not all-target qualification of a successor |
| `fbdd574dbe3aac26fd6a27b8878ee13879d890ea` | Format; 30 application tests, then 15 DB and 8 settings tests passed in separately retained runs | 53 passes on this revision, not a rerun on the final regression or documentation successor |
| `8f10d54d97f49f42ff219c26b025d32b770ac6bf` | Format passed; discovery build failed with two E0609 and two E0599 errors | Zero tests discovered/executed; execution skipped, failure retained |
| `6f80dec3f9b5772d619474c8f01a51059c3c46c0` | Format, exact-one discovery and exact-one execution passed for `fresh_concurrent_requests_dispatch_one_opening_through_exact_turn_settlement` | App libtest build and one test, not all targets/full suite or another 53-case run |

The failed `8f10d54d` packet was correctly stopped by the host; the earlier static API-binding acceptance was wrong. Four identifier substitutions (`Message.message_id` and `WorkflowRepository::load_owning_authoritative_turn`, twice each) repaired the test. From `fbdd574d` through `6f80dec3`, the entire delta is one 310-line test addition; production and pre-existing test/fixture bytes are unchanged. The passing fresh regression establishes one Accepted and one AlreadyExists, one generated opening and one provider entry through the captured durable turn's Completed settlement. It does not prove perpetual quiescence, explicit worker shutdown/join or real-provider production behavior. The documentation-only successor does not relabel any execution as a run on its own HEAD. Normal applicable hosted checks and review of the actual published head remain separate; no merge, deployment, full-suite/all-target-on-candidate or live-provider/UI journey is claimed.

## Verification Summary

The inline-research regression exercises delegation, real bounded SQLite and Bash
tool dispatch, terminal submission, and normal parent fan-in using a deterministic
model. It asserts the exact nine-tool child surface, a real file write beneath the
explicit Coordinator home target, and persisted absence of ambient cwd and
WorkScope attachment. Companion regressions cover missing/invalid Bash targets,
child handle inspection, explicit file paging, parallel research, rejected
Work/cwd requests before admission, and model selection in the Coordinator schema.
Reducer regressions cover mixed result/error submissions and stale task proposals
from children without a default directory: each rejected round persists matching
error results and requests another model turn without executing tools or notifying
the parent prematurely.

Local macOS qualification passed 57 registry tests, 11 native-launcher tests
using the required existing launcher, and 11 focused runtime tests. Runtime
coverage includes causal live delivery and common acceptance ordering,
parent-cancellation cleanup, durable database acceptance, ordinary/unrelated
isolation, terminal versus Interrupted/Recreate behavior, and real foreground
Bash delegation. Two ordering regressions failed before the cleanup hooks were
added. Linux real-background SIGKILL/tombstone and result/error-before-parent-resume
regressions run in hosted CI; [PR #1027](https://github.com/scottopell/phoenix-ide/pull/1027)
carries exact-head Linux and macOS results.
The earlier mixed-terminal/task-proposal fix passed 210 state-machine tests.
Five cancellation-boundary regressions pass locally; disabling the start hooks
makes four fail while ordinary Work isolation still passes. The initialized-home
parent regression fails with WorkScope controller identity and passes with
Coordinator control; the real child Bash round-trip and cleanup-order regressions
also pass. These local results do not establish Linux signaling, deployment or
measured token savings.

The bounded API guidance (ADR-113, qualified by ADR-397) uses non-exhaustive, contract-grounded recipes. Exact user-provided answers may be relayed through the structured-question response endpoint; delegated Coordinator decisions require the eligible native watched-question tool so they retain Coordinator provenance. Generic inspect/unblock instructions are not decision authority; approvals must never be fabricated or delegation extended. Gap inventories are illustrative and qualified by inspected deployment/source, permitting verified supported alternatives and bounded state reads, not invented guarantees/receipts, database/private-handler bypasses, or background monitors. It does not add tool or runtime capabilities. The recipe distinguishes current request freshness from idempotency, requires complete answers despite the backend's lack of completeness enforcement, posts once, and reconciles uncertainty against the original target without treating conflicts as success. Source/wire/UI anchors and offline Python drift checks are described in `../builtin-skills/executive.md`. Prompt/built-in/continuation Rust regressions are authored but intentionally unrun locally; no live API/question calls, instruction activation, merge or deployment are claimed.

The Coordinator dispatch regression checks that successive requests with changing transcript evidence retain exactly one stable system block and the same conversation cache key. Shared global-query and Bash-target tests retain coverage of explicit fact discovery and authoritative scope validation.

The coordinator-drive evaluation used 26 synthetic model trials (18 initial, eight follow-up) with fake bounded tools. The active button induced useful owner follow-ups; the revised C2 candidate resolved a conflicting mandatory-report rule and stayed quiet on two corrected event samples. The user rejected both representative eval outputs as opaque and procedural; C2 prose is not the selected product text. The final shorter work-focused prompt draws on those results and human direction but has not been live-evaluated. Historical variants use an archived baseline system prompt so product edits cannot retroactively alter the evaluated arms. Fake message acceptance does not prove actual recipient work, and the single fixed-handoff continuation case does not qualify the changed summary wording.

Compaction runtime, database, and property tests cover full accepted user-edited handoff retention, message-identity deduplication, absent provenance, reset/stale exclusion, provider budgets, assistant-leading recent history, and pre-dispatch recoverable failure. The opt-in `live_three_compaction_comparison` exercises three successive handoffs and diagnostic resumption probes under generic instructions, Coordinator instructions alone, and Coordinator instructions with protected input. It requires explicit model/output settings and is excluded from normal CI.

A bounded `gpt-5.5` comparison retained the paused workstream, owner succession, cancellation, deployment limit, and evidence distinctions through all three protected handoffs. Both unprotected arms lost earlier obligations when trimming removed their handoffs; Coordinator instructions alone improved next-action routing but could not recover omitted facts. This is one synthetic sample per arm, not a statistical quality guarantee or full runtime replay. Task 45014 records the fixture and interpretation.

Coverage verifies operator-level application-data reads, read-only SQLite authority, denied internal/filesystem/mutation operations, statement cardinality, SQL/column/row/serialized-output/work bounds, typed results, stable ProductConversation reads through the current transcript, exact transcript pinning, ambiguous target rejection, WorkScope target resolution and no-default behavior for Coordinator unsandboxed Bash, source-only containment and Coordinator-owned durable SVG publication, current-context app-local citation navigation with a Coordinator return origin, transcript paging, writing-versus-restricted tool boundaries, chat-first responsive layout, current watch add/remove refresh and readable identities, process-local Bash inspect/stop platform truth, shared message acceptance semantics, and self-target rejection without dispatch.

Reference-resolution coverage verifies point-in-time current-member and WorkScope selection for stable ProductConversation references during concurrent continuation, metadata-only stable resolution in the presence of oversized decode-poison message and continuation payloads, historical-member pinning for exact transcript references, active and retired lifecycles, allocated-worktree and unowned-cwd environments, worktree-preferred effective paths, cwd fallback, no-environment scopes, missing attachments, unavailable records, and explicit server-filesystem path semantics.

### Global Ember liveness checks to run

Runtime evidence is pending. Use disposable data and count durable acceptances and scripted provider entries, not only UI messages or return codes.

- Settle genuine work with no source, then repeat with two sources and remove the last one by source settlement without a deliverable event, unwatch, cancellation or timer removal. Compare runnable local ownership against idle, historical and waiting records; compare remote enrollment with an authenticated deliverable staged fact.
- Verify that direct and steering work, a due-but-unaccepted reminder and an eligible watch fact beat the check. Exercise done/wait, delayed declarations, genuine input after a declaration, exact Stop, failure, recovery, question, approval, pause, disabled or unconfigured state, and missing or unused Ember.
- Race discovery, ordinary input, source changes and a continuation opening across acceptance. Restart before acceptance and after a committed acceptance with its acknowledgement withheld. Verify an unchanged stable allowance on deferral, one acceptance for the exact reserved occurrence, and no rearm after reconciliation settles.
- Inspect the stored input, transcript and model request for system attribution and fixed non-authorizing text; check typed decision reasons without repeated idle diagnostics.

## Scope

The scope is on-demand relational orientation, one durable chat-first Coordinator conversation, bounded current-watch and still-running Bash activity surfaces, bounded global reads, explicitly WorkScope-targeted local operation through unsandboxed Bash, bounded publication of a staged static SVG owned by the Coordinator transcript, singular text-message delivery to existing non-Coordinator conversations, and a compact active check-in action bounded by existing authority.

The Coordinator uses ordinary admission for chat, watch notifications and reminders. Watches follow ordinary stable conversations across continuation and report future facts without restoring an ambient activity snapshot. Notification acceptance does not establish execution or recipient understanding. The specified reconciliation input also uses direct admission; it neither replaces ordinary notifications nor inspects unmonitored work.

## Out of Scope

- Database writes, attached databases, extensions, filesystem functions, or SQLite internal and FTS shadow storage.
- Phoenix-wide tools for restricted planning conversations or ordinary sub-agents; Coordinator children receive bounded global readers and explicitly targeted Bash.
- Images, files, skills, user-agent metadata, or lifecycle commands in cross-conversation messages.
- Batch-action transactions or atomic fan-out.
- Dedicated conversation-creation, task-lifecycle, approval, repository, filesystem, or workspace mutation tools for the Coordinator; user-authorized supported HTTP APIs remain available only through explicitly targeted Bash. The inspected source's recipe gaps include aggregate-targeted lifecycle operations, uniform operation receipts, general conversation retry, and caller-idempotent cancel; this illustrative inventory is not a deployment-wide denylist. Verify the selected deployment/source contract before relying on a gap or a supported alternative.
- Ambient monitoring outside explicitly enrolled conversation watches.
- A separate transcript/composer runtime for the Coordinator.

## Input provenance and explicit watches qualification

REQ-GR-014 is implemented across trusted admission, steering, persisted history, search/resolve output, web and iOS attribution, and model-bound text. Historical unrecorded input remains unknown. Focused provenance tests and web checks pass; final exact-head CI/review remains the release gate.

REQ-GR-015 has explicit Global watch tools, normalized obligations, source-transaction production for direct and initial creation execution, continuation suppression, ordinary durable admission, and Close/unsubscribe ordering. Focused DB coverage includes future-only enrollment, accepted-input deduplication, continuation outcomes, cancelled Close, and creation execution. No subscription scheduler or pause-on-Stop mode is added. Cancellation packets report cancellation without fabricating a human actor where the persisted source lacks that attribution. End-to-end live idle/busy model execution and the full failure-path coverage remain qualification obligations, not implied by focused DB tests.

### Canonical short navigation qualification

The routing candidate makes ordinary stable links canonical at `/c/<product-id>` and carries explicit transcript selectors on historical links. Reconciliation with main `667909a16` preserves predecessor recall, Close read-only projection, and wait-event behavior. The 123 focused alias/desktop-owner/Global/product-page tests, TypeScript checking, and focused ESLint pass; bounded independent source review found no integration blocker. Exact reconciled-head hosted Rust and broader checks remain pending. The retained exact-`3fadb` Debug artifact is available for the single queued RC manual OS-URI/WKWebView check; that manual check is not a source-integration gate and has not been claimed complete. This is candidate status, not a deployed-behavior claim. ADR-089 records the approved identity interpretation.

## Historical mandatory Close failure events

Close records no cleanup failure, so nothing produces a mandatory event and the schema rejects new ones ([ADR-338](../adrs/338_retire-retained-close-attempt-records.md)). Existing `mandatory_close_failure` rows keep their payload and delivery state; a pending one remains deliverable.

## Durable wait-entry extension

The persistence producer covers modern question request IDs, task-approval wait entry, and legacy question wait entry through the existing outbox. Identity-less entries allocate the occurrence ID in the state/outbox transaction; repeated identical pending state does not allocate another event, and historical enrollment does not replay it. No additional wait lifecycle table or scheduler is introduced.

Rust regressions for identity-less entry/re-entry, restored state, historical enrollment, and nonterminal active turns are authored but await hosted execution. Actual dispatcher-to-subscriber resume and full restart/race acceptance remain open; task 46007 is not complete. Earlier standalone-seam counts above are historical evidence, not qualification of this extension.


## Local Coordinator home delivery

Source implementation introduces an instance-owned singleton scope, explicit `coordinator_home` environment, migration 127, startup reconciliation, cleanup fences, explicit scoped resolver support and desktop/mobile home browsing. Home is `<resolved data_dir>/coordinator/`; the ordinary ProductConversation scope relation remains separate. No Git repository is initialized. Notes are historical data, not automatically read by compaction. Suggested `notes.md` and `evidence/` pointers do not imply those files exist.

Ember’s Coordinator-only home context keeps the fixed breadcrumb for `<home>/AGENTS.md`. Live Coordinator turns load that single optional file on supported Unix platforms, at most 8 KiB of regular UTF-8, as subordinate workflow guidance in the system prompt. Missing or rejected files leave the breadcrumb in place. The snapshot is reused across the turn and refreshed on the next admitted turn, restart, or Continue; Authority and home metadata stay live. Like ordinary repository guidance, the playbook consumes context under existing estimates and reserves; provider counting remains best-effort. The prompt inspector and compaction/shortening generation omit the file. Successor capacity previews use current ordinary overhead without freezing the live snapshot. Explicit scoped Bash inspection still produces ordinary tool output that may be retained in the transcript. Neither path grants authority.

| Requirement | Verification status | Evidence surface |
|---|---|---|
| REQ-GR-016 | Implemented; hosted qualification passed | DB/startup/continuation and prior-schema preservation/rollback tests; exact source `97f39d517` passed the hosted Rust lane. |
| REQ-GR-017 | Implemented; focused live-request and filesystem fixtures for the playbook | Real scoped Bash discovers its ID from system context, writes/reads files, continues/restarts and rediscovers; desktop/mobile grounding and shared containment regressions. Playbook fixtures cover bounded reads, role separation, a route without provider counting, live-turn replacement and accepted Continue openings. |
| REQ-GR-018 | Documented operational contract | No automatic pruning/import; manual offline paired backup and deliberate owner file cleanup; ordinary Close/Delete independence exercised in isolated E2E. |

### Backup, export and cleanup

Conversation export exports transcripts, not home bytes. A DB-only deployment snapshot is not a Coordinator-file backup. To retain complete state, stop Phoenix; back up its SQLite database and `<resolved data_dir>/coordinator/` together; retain the configured location and permissions. Restore offline at the same configured canonical location, then restart and inspect startup validation. Do not change `PHOENIX_DATA_DIR` to silently relocate an existing binding. Missing bound directories or mismatches stop initialization; restore retained files deliberately rather than auto-create an empty replacement.

Files persist until the owner deliberately deletes selected historical notes/evidence with explicit scope-targeted operations or an offline operator cleanup. Keep the home directory and binding. Full instance decommission is an explicit stopped-runtime database/data removal, not ordinary close/delete or a new cleanup API. No automatic recovery or cross-version restore guarantee is added; compatibility requirements govern.


### Qualification record

The implemented source at `97f39d517d4de299abd60023e040e5e486af3e05` passed [hosted CI 38509024448](https://github.com/scottopell/phoenix-ide/actions/runs/38509024448): Rust, actual codegen/stale guard, musl production-feature compile, Clippy, UI/specs, E2E and task validation. The same head passed [macOS 38509024546](https://github.com/scottopell/phoenix-ide/actions/runs/38509024546). [PR #910](https://github.com/scottopell/phoenix-ide/pull/910) holds final-head check state and review/failure evidence. Production integration/deployment is not implied.

Independent frozen-source review plus cleanup/SVG/E2E review and subsequent exact-delta reviews found initial runtime-field, ownership-overlap and test-oracle defects; they were fixed and qualified. Reviews are bounded static evidence, not exhaustive proof. Lightweight isolated SQLite preservation/rollback checks and 15 focused UI regressions also passed. No generated TypeScript was hand-edited; hosted genuine codegen completed with a clean stale guard.

Retained failed runs are linked in the delivery task and PR rather than treated as pending successes. Integration must reconcile the concurrent unmerged ADR-101 reservation against the actual main ledger while preserving both decisions; no forced renumbering is performed ahead of that integration. No merge/deploy admission has been granted by this delivery record.

### Exact transcript citation rendering candidate

The browser candidate promotes opaque `@transcript:<id>` and `@transcript:<id>#message-<id>` destinations from their original parsed Markdown URLs before URI normalization. The `/transcript?source_transcript=<encoded-id>` entry uses the existing exact-member admission checks. Ordinary admission replaces the entry with the immutable product route while retaining its source pin; Global admission uses a query-pinned route. All ordinary aliases share the same aggregate reader owner. Malformed destinations remain subject to the default sanitizer; image sources are not promoted.

The transport candidate carries opaque identities in JSON bodies for additive authenticated read aliases, delegating to the existing conversation, message-window, ordinary snapshot/history and Coordinator route/history handlers. Existing GET routes are unchanged. This avoids browser dot-segment normalization without restricting the identifier domain or adding cross-version fallback. Hosted Rust execution remains required to qualify the new handlers and database regressions.

Focused Markdown/router tests cover the reported Proposal citation, exact source/message preservation, return-origin state and unsafe controls. Alias integration tests cover historical-member admission and explicit missing-target errors using mocked backend responses. These tests do not establish a deployed or installed-iPhone result; target hydration and physical navigation remain distinct acceptance surfaces.

Browser-successor verification: 533 focused tests across six suites pass, and the `dev.py check --lanes tsc` lane passes. Independent source review accepted the browser correction subject to the HTTP transport and hosted-CI gates. Regression coverage includes original-versus-percent-spelled identity, definitions/prepared trees, ordinary/Global admission, duplicate/foreign pins, encoded static entry spellings, acquired-history retention and pending selection through Back/Forward. This is not full resolver, deployed-host or physical-device acceptance.

Transport verification: actual client methods are exercised through WHATWG URL/Request serialization for normalization-sensitive IDs; server tests independently exercise the full router with database fixtures, malformed/duplicate JSON, owner authentication and foreign history cursors. These are complementary client and handler tests, not a browser-to-server socket or deployed proxy test. Ordinary transcript fixtures use the production insertion path; opaque ProductConversation keys and Coordinator rekeys additionally stress the schema-permitted persisted domain, not public creation API acceptance. Independent transport source review approved contingent on hosted Rust validation. The corrected source-call fixture and API suites pass 99 tests.


### Federated paging boundary

Federated conversation reads require `next_cursor` to be present in peer responses; explicit `null` and numeric values remain valid. A remote stable `@conv:` reference is accepted only at cursor zero. If that first page has more content, continuation uses the exact `@transcript:` identifier in the evidence header so a ProductConversation transition cannot silently apply the old offset to a different transcript. This is intentionally less convenient than local paging: local nonzero-cursor `@conv:` reads remain unchanged and are not source-bound. The bounded Federation guard does not introduce an opaque or structured cursor contract and does not claim local source-binding parity.

Each federated page request examines at most 12,992 physical message rows in at most 203 bounded-history fetches. Visible rows, hidden rows, and cursor-prefix replay share that budget, and the final fetch is capped to its remaining capacity. If the budget cannot establish either rendered continuation or physical transcript EOF, the destination returns an actionable `422` with no page, continuation cursor, or EOF indication. The failure has no resumable scan position; repeating the unchanged request restarts the same scan and does not advance, so the caller must inspect the transcript locally.

This row budget bounds work rather than wall-clock duration. It does not provide SQLite interruption, and an outer HTTP deadline does not establish that underlying SQLite work stopped.

### Outcome delegation refinement

Both Coordinator language variants include an explicit outcome-delegation rule and three hypothetical Coordinator → owner contrasts: repair/rerun autonomy, CI follow-through without merge permission, and local investigation without an unauthorized shared-server restart. Existing reporting/silence examples and authority guidance remain unchanged. The additional block is 185 words / 1,224 Unicode characters (plus its two-newline separator); previous base-text ceilings remain checked separately. The user accepted this prompt-size increase as an exception; it is not a same-size rewrite. Static source and unit assertions check role consistency and retained boundaries; they do not demonstrate live agent behavior. No runtime, Goals, tool authority, merge or deployment behavior is added (ADR-212).

### Ember persona

The Phoenix-language Coordinator prompt opens with a 524-word / 3,165-character Ember persona block (ceiling 550 words / 3,300 characters, checked separately from the base and delegation sections). It replaces the former one-clause identity and the superseded "Write for a busy user missing history" sentence; all other reporting, silence, security and delegation guidance is unchanged. Caveman, UI labels and internal Coordinator naming are unchanged. Static checks do not demonstrate live voice quality (ADR-214).

The web list navigation presents one pinned compact Ember entry (Global coordinator), outside ordinary conversation lifecycle/counts, on desktop and mobile; the collapsed desktop rail retains an accessible Ember mark. The existing `/global` singleton route is unchanged. Loading and return-navigation identity use Ember. See REQ-GR-023 and ADR-229. Focused UI tests cover web entry navigation and accessibility naming.

## Reproducing the assembled tool inventory

The opt-in `runtime::tool_surface_inventory::export_coordinator_tool_surface_inventory`
fixture calls `RuntimeManager::coordinator_tool_registry`, then the same
`SpawnCatalog::resolve`/`tool_definition` used to specialize configured spawn
choices. It exports both instruction languages, with/without the authenticated
built-in skill catalog, and generic versus synthetic configured worker/tier
choices. Every entry includes the actual descriptions, input schemas, deferred
flags and byte/word measurements. There is no separately maintained tool roster
or fixed tool count.

An ordinary test assembles these same variants and checks optional authenticated
skills, configured worker/tier specialization, unique installed names,
provider-compatible object roots and the corrected watch guidance. The opt-in
exporter reuses that assembly; neither path dispatches model or action tools.

```bash
PHOENIX_TOOL_INVENTORY_OUTPUT=/absolute/path/tool-surface.json \
  cargo test -p phoenix_ide export_coordinator_tool_surface_inventory -- --ignored
```

The fixture uses an isolated database and an offline model configuration; it
performs no provider requests or target mutations. It describes that synthetic
configuration, not installed production options or a provider's token accounting.
Final inventory execution must follow integration of newly registered tracking
tools. Existing create/rename/generated-continuation/Goal capabilities and
provider-compatible nested schemas remain their owning contracts, not new work
commissioned by inventory generation.

The watch description distinguishes local question/task-approval wait entries
from selected-peer v1 terminal facts. A wait is not execution completion. The
registry composition comment no longer incorrectly claims that host-supplied
creation tools are absent. These are guidance corrections, not watch timing,
lifecycle or protocol changes.

The description also names supported local Goal metadata changes. Under
REQ-GR-015 and REQ-GOAL-AC-002, the installed Goal control path calls
`coordinator_watches::goal_facts::settled_change_tx`: eligible enrolled open
ordinary sources receive a `goal_change` occurrence keyed to the saved Goal
version. Disabled control emits none, and the generic Goal report path excludes
progress-only `Report` changes. This wording does not promise a notification for
every progress report or change peer terminal-fact v1.

The final runtime candidate at 2e098a302 compiled and exported eight synthetic
variants. Its ordinary inventory matrix, opt-in export and real local-read
recovery fixture pass; earlier registered watch-list (three) and coordinator
prompt (seven) regressions also passed. The fixture smoke test exercises actual
list/query/read/search/resolve/think tools against a retained isolated file
SQLite database and runtime environment, and rejects remote/effectful dispatch.

One separately prepared and independently reviewed real-model trial on
`gpt-6-astra`, requested high effort, the normal discovered Codex route,
PhoenixNative instructions and authenticated skills recovered on its first tool
call: `list_watched_conversations {"request":{"op":"local"}}`. The actual enrolled
watch was returned and the final answer correctly reported one idle conversation.
There were no UUID guesses, remote selections, effectful attempts, helper denials
or errors. Two provider requests used 21,921 observed input tokens including cache
and 74 output tokens. The frozen budget was not expanded and there was no retry.
The trace, binary, prompt and definition hashes and exact scope are recorded in
`scripts/qa/ember-watch-recovery/README.md`.

This qualifies one synthetic retained-history/model read-selection and actual
registered-dispatch journey. It does not qualify full runtime input admission,
production activation, every provider or final integrated context. Exact final
CI and the inventory rerun after tracking/event integration remain required;
phase 1 stays open for that final composition evidence.
