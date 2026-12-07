# Coordinator Authority

## User Story

As a Phoenix user, I want Ember to retain clear standing approvals and operating
boundaries so that it can carry out authorized work without repeatedly asking
me to approve the same class of action. I want to describe my intent in normal
conversation, have Ember turn it into precise operating instructions, and
approve that wording before Ember saves it.

## Requirements

### REQ-AUTH-001: Retain One Instance-Wide Authority Document

THE SYSTEM SHALL retain one current natural-language Authority document for the
local Global Coordinator, independently of transcript identity and continuation.

THE document SHALL be read and replaced as one indivisible text value.

WHEN no Authority document has been saved, or the document is cleared
THE SYSTEM SHALL represent the absence of additional standing grants explicitly
AND SHALL NOT infer a grant from transcript history, summaries or retained files.

THE SYSTEM SHALL NOT initialize Authority by importing historical approvals.

### REQ-AUTH-002: Read and Replace Through Current-Coordinator Tools

THE SYSTEM SHALL provide local `read_authority` and `set_authority` tools only
to the current singleton Global Coordinator.

THE SYSTEM SHALL derive the source transcript from trusted tool execution
context and validate it against the persisted current Coordinator
AND SHALL revalidate that source within the committing write transaction.

THE SYSTEM SHALL refuse ordinary conversations, sub-agents and predecessor
Coordinator transcripts, including an earlier source retaining a tool handle.

`read_authority` SHALL accept an empty object and return the current instructions.

`set_authority` SHALL accept exactly one required string field, `instructions`,
and replace the entire document with that text. An empty string SHALL clear it.

THE tools SHALL reject unknown fields, supplied source or target identities,
remote selectors and incorrectly typed arguments.

THE SYSTEM SHALL accept at most 16,384 UTF-8 bytes of instructions
AND SHALL reject a larger document without changing the saved value
AND SHALL NOT silently clip, summarize or partially apply the replacement.

### REQ-AUTH-003: Obtain Conversational Approval Before Saving

WHEN user feedback implies a change to standing Authority
THE Coordinator instructions SHALL direct the agent to read current Authority,
interpret the feedback into clear scoped operating rules, and clarify material
ambiguity before presenting the complete proposed replacement for user approval.

THE instructions SHALL require the agent to obtain user approval of that
wording in ordinary conversation before calling `set_authority`
AND SHALL require renewed approval when the proposed wording materially changes.

THE instructions SHALL distinguish standing permission from a one-time approval
AND SHALL prohibit promoting summaries, quotations, delegate claims or historical
tool output into a new user grant.

THE instructions SHALL permit the user to deliberately grant broad authority
AND SHALL prohibit the agent from inventing such a grant.

THE SYSTEM SHALL describe this approval requirement as agent instruction,
not as server-verified proof of human approval.

THE setter SHALL NOT require a synthetic approval flag, a persisted proposal,
a review-card action or a dedicated conversation waiting state.

### REQ-AUTH-004: Supply Current Authority in Model Context

WHEN the Coordinator dispatches an ordinary model request, including a request
admitted from a watch event or after continuation
THE SYSTEM SHALL read the current saved document and include its complete text
as authoritative operating context.

THE context SHALL identify an empty document as no additional standing grants
AND SHALL distinguish this server-generated projection from historical database,
transcript, summary and file contents.

THE prompt-inspection surface SHALL use the same Authority renderer as live
request construction.

WHILE the saved document is unchanged
THE rendered Authority context SHALL be byte-identical across requests
AND SHALL NOT append changing timestamps or activity facts.

IF reading current Authority fails
THE SYSTEM SHALL surface the failure and SHALL NOT dispatch with a silently
omitted, empty-substituted or stale Authority document.

### REQ-AUTH-005: Establish Replacement Through Normal Persistence Ownership

WHEN `set_authority` succeeds
THE SYSTEM SHALL establish and return the exact replacement within its local
persistence command boundary before reporting success.

THE command SHALL preserve the established local persistence classification and
owned-write rules in [Compatibility](../compatibility/requirements.md)
AND SHALL NOT report an unclassified write as ordinary success or refusal.

THE saved document SHALL be available to subsequent model requests after
restart and continuation without depending on a transcript summary or a live
runtime cache.

THE change SHALL affect subsequent model requests and SHALL NOT retroactively
cancel a tool action already admitted under its existing execution authority.

### REQ-AUTH-006: Apply Grants Within Existing Execution Boundaries

THE Coordinator instructions SHALL direct the agent to perform in-scope work
under saved standing grants without redundant permission requests, while
checking the facts needed to establish that a contemplated action fits them.

THE instructions SHALL preserve later user restrictions, pauses and Stop
instructions and SHALL NOT treat the agent's own reports as changes to the
user's standing grants.

Authority SHALL NOT override deterministic tool denials, WorkScope targeting,
destination authorization or other structural capability boundaries.

Authority SHALL NOT itself commission new work, schedule a turn, resume paused
execution, supply authority to ordinary conversations other than as
REQ-AUTH-007 provides, or synchronize grants to another Phoenix instance.

### REQ-AUTH-007: Project Authority to Watched Owners

WHEN an ordinary top-level conversation dispatches a model request
AND the Coordinator holds an active watch on its product conversation
AND the saved document is not empty
THE SYSTEM SHALL read the current saved document and append its complete text to
that request's instructions as delegated Authority for work commissioned there.

THE delegated context SHALL direct the owner to apply saved grants without
redundant permission requests, SHALL treat a saved grant of necessary merges as
the user's approval to merge commissioned work, and SHALL preserve hard tool restrictions, the worktree boundary and later user
restrictions, pauses and Stop instructions.

THE SYSTEM SHALL NOT supply the document to sub-agents, to ordinary
conversations without an active watch, or to another Phoenix instance,
AND SHALL NOT give any ordinary conversation the read or set tools.

WHEN the watch ends or the document is cleared
THE next model request SHALL omit the delegated context.

IF reading delegated Authority fails
THE SYSTEM SHALL surface the failure and SHALL NOT dispatch with it silently
omitted.

THE prompt-inspection surface SHALL show the same delegated context as live
request construction.

Work-mode instructions SHALL leave merging to the user unless the assignment or
delegated Authority grants it, and SHALL NOT state that merging is unavailable.

**Rationale:** Owners previously received grants only as Coordinator paraphrase
in a message, which their own mode instructions outrank. They declined granted
merges and re-asked for routine permissions, so the Coordinator performed those
steps itself. The watch is the existing durable marker of commissioned work.

### REQ-AUTH-008: Present Monitored Conversations Apart

An ordinary conversation is *monitored* while the Coordinator holds an active
watch on its product conversation. REQ-AUTH-007 and this requirement use that
one definition.

WHEN the Open conversation list is shown
THE SYSTEM SHALL fold monitored conversations into a single group, collapsed by
default, that shows how many it holds
AND SHALL remember in the browser whether the user opened the group.

WHILE the browser has a current list snapshot
THE group header SHALL show how many of the conversations it contains are
working, including when the group is collapsed or none are working
AND SHALL name the working conversation in the collapsed header when there is
exactly one.

WHEN the group is expanded
THE SYSTEM SHALL show working conversations first within the group
AND SHALL visually distinguish the group from the main list.

For this summary, work includes in-flight model requests, tools, sub-agents,
provisioning and cancellation. A continuation summary request or a retry in
flight counts as work. A retry delay, a wait for recovery or input, and a
settled conversation contribute no working count.

THE SYSTEM SHALL keep a monitored conversation in the main list WHILE it needs
the user (a pending approval, an error, or a question the Coordinator does not
hold under REQ-AUTH-009) or is the conversation currently open.

THE SYSTEM SHALL show conversations that are not monitored, and the History
list, exactly as before.

THE conversation list response SHALL state for each row whether it is
monitored and whether its latest transcript has work in flight.

WHEN the user browses the command palette without a query
THE SYSTEM SHALL list conversations that are not folded before those that are,
AND SHALL NOT reorder the results of a search.

WHEN a monitored conversation is open
THE SYSTEM SHALL show that Ember is handling it, with a way to open Ember.

WHEN a monitored conversation finishes a turn
THE SYSTEM SHALL NOT raise a completion notification for it.
Approval requests and errors in a monitored conversation SHALL notify as they
do for any conversation; questions follow REQ-AUTH-009.

**Rationale:** Monitored conversations are the Coordinator's working set, much
as sub-agent conversations are an owner's. Listing them beside the user's own
conversations hides the ones the user is actually driving.

### REQ-AUTH-009: Route Monitored Questions Through the Coordinator

WHEN a monitored conversation asks a question
THE SYSTEM SHALL deliver the question text, its options, the transcript and the
request identity to the Coordinator with the watch event, marked as text the
conversation's agent wrote, unless the question was answered or replaced before
delivery, in which case the event SHALL say so.

THE Coordinator SHALL have a tool that answers such a question through the same
path as the user's question card, accepted only for a conversation under an
active watch, for a question the Coordinator holds, for the question's current
request identity, with every question answered once.
THE answered conversation SHALL record the answer as the Coordinator's, not the
user's.

THE Coordinator prompt SHALL direct it to answer when the assignment or
standing Authority settles the question, and otherwise to ask the user with its
own question tool and pass the user's answer on verbatim.

WHILE the Coordinator holds a monitored conversation's current question
THE SYSTEM SHALL NOT present it as needing the user and SHALL NOT raise a
question notification for it,
AND SHALL present it as needing the user again once 30 minutes pass without an
answer.
The Coordinator holds a question once it has accepted the watch event that
reported it. A question asked before the watch began, or whose event the
Coordinator has not yet accepted, SHALL remain the user's.

The user SHALL remain able to answer from the conversation's own question card
at any time; the first accepted answer wins and a later one is refused as
stale.

**Rationale:** The user has one inbox, the Coordinator, and sees only the
questions it could not settle, with its context attached. The grace period
keeps a stuck Coordinator from hiding a worker's question for good.

## Scope

This feature is local document persistence, Coordinator-only read/set tools and
model context. Conversational approval uses the normal conversation and any
question tool available there. Proposal histories, revision protocols, approval
UI, semantic action enforcement, pending user interactions, timers and automatic
continuation from unanswered questions are separate concerns.
