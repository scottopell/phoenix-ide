# Durable Ember tracking

## User need

The user can return to commissioned work and useful questions after detours and continuations without reconstructing the request or maintaining a separate project manager.

### REQ-TRACK-001: Singleton memory

THE SYSTEM SHALL retain one list owned by the stable Coordinator aggregate, independent of its current transcript and generated summaries. An item SHALL distinguish requested work from a bookmark; neither stored prose nor a bookmark grants execution authority. Goals own worker execution and events supply facts; neither their completion nor PR completion SHALL automatically resolve a tracked outcome.

### REQ-TRACK-002: Durable structure and retirement

THE SYSTEM SHALL persist stable item identity, title, purpose/current note, historical resumption note, tracking/resolved/dismissed disposition, checked integer-microsecond timestamps and monotonic revisions. Resolved/dismissed items SHALL require a nonblank reason and remain available for inspection and subsequent matching. Ordered typed references/evidence SHALL be child rows, retained independently of source or peer deletion. The system SHALL NOT automatically expire items.

### REQ-TRACK-003: Native operations and authority

THE current Coordinator SHALL have bounded list/read/record/update/retire/reopen operations through one native tool and application service. Source transcript and executing call identity SHALL come from trusted context and be revalidated transactionally. Ordinary conversations, children and predecessor Coordinator transcripts SHALL NOT mutate the list. Mutations SHALL compare expected revisions; exact trusted-call retries SHALL return retained receipts, while changed intent under the same call identity SHALL conflict. Unclassified local SQLite authority SHALL close runtime authority before ordinary publication.

A new native write SHALL validate the exact current call and arguments against the durable `ToolExecuting` round, whose assistant message is not yet checkpointed. It SHALL NOT require or manufacture an earlier assistant-message row. Exact retained replay SHALL revalidate current Coordinator authority and return the saved receipt without applying again.

### REQ-TRACK-004: Evidence and reconciliation

New source observations SHALL append evidence, not mutate previously reviewed observations. A derived evidence-since-review projection SHALL distinguish historical notes needing reconciliation from an explicitly reconciled resumption point. New evidence SHALL invalidate the ready-next-step projection atomically; identical evidence SHALL not manufacture review work. Explicit reconciliation SHALL compare item and evidence revision, preserving user restrictions. Reviewed is not permission. Scanner append SHALL NOT rewrite notes, advance review, retire/reopen, grant authority or lift a pause.

### REQ-TRACK-005: Bounded inspectability

List/detail results SHALL identify captured registry/item revisions, counts, omissions and continuation pointers. Saved historical notes, new evidence and reviewed resumption points SHALL be visibly distinct. Missing sources SHALL remain explicit uncertainty. Full notes/evidence SHALL be read on demand, with bounded pages. An omitted item SHALL NOT be represented as reviewed, complete or ready.

The writer SHALL reject saved data that cannot be fully inspected through supported reads. Complete serialized detail results SHALL remain below the executor's tool-output clipping limit, preserving valid JSON, lossless accepted notes and honest child pagination even with escaped text.

WHEN reading scanner evidence provenance in tracking detail, THE SYSTEM SHALL return recognized origin labels unchanged. For an unrecognized stored label, it SHALL log the mismatch and return `unknown_historical` for that evidence's origin label without failing the page, dropping the evidence or changing the stored row. The fallback SHALL represent untrusted provenance for display only; it SHALL NOT change review state, source classification or execution authority.

The conversation UI SHALL present recognized system-generated saved tracking observations as compact, collapsed-by-default historical snapshot cards whose collapsed line shows captured counts and the captured review topic when present. Structured historical details, original safety language and raw payload SHALL remain available on deliberate expansion, and copy SHALL preserve the original message. Saved tracking observations SHALL NOT be conversation navigation stops (REQ-CONV-023); their message anchors SHALL remain exact so a link or find result still positions on the observation. Recognition SHALL require authoritative system-generated origin and a supported valid observation payload; copied ordinary user text SHALL keep its ordinary prompt presentation, and malformed observations and unknown system inputs SHALL use the generic collapsed system-input row (REQ-CONV-023a), expanding to their original text. The presentation SHALL NOT change stored or model-delivered content, imply live worker state or user approval, or change tracking/scanner execution semantics.

The conversation UI SHALL present each `tracking` tool call in plain language in both the compact tool strip and the expanded tool card, leading with the operation, the item title and the outcome. A title SHALL come from the call input, the call result, or a sibling tracking call in the same tool-only turn group; when none is available the item SHALL be identified by a short identifier, never a full UUID. Expanded cards SHALL show the kind (requested work or bookmark), the disposition or outcome, and any note, resumption or retirement reason, and SHALL keep evidence quotations, references, revisions, scanner provenance and raw input/output behind collapsed disclosures. A failed call SHALL show a plain-language reason (for example, a revision conflict that requires rereading the item) with the raw error available on expansion. Runs of two or more successful read-only lookups MAY collapse into one expandable group in the compact strip, but every call SHALL remain individually inspectable and failed, conflicting or still-pending calls SHALL always render as their own visible entries. Stored tracking text SHALL be rendered as inert text, and unknown operations, partial payloads and cleared results SHALL degrade to a generic summary without failing the transcript.

### REQ-TRACK-006: Prefix-preserving continuity

At existing admitted Coordinator turn/wakeup boundaries THE SYSTEM SHALL append changed bounded tracking observations to durable transcript tails. It SHALL NOT change system instructions, prepend changing state, rewrite earlier messages or repeatedly append unchanged state during model/tool loops. Current registry data SHALL remain recoverable after continuation independently of its summary. Observations SHALL be labelled captured historical data, never user instructions or current worker status.

### REQ-TRACK-007: Useful, quiet attention

THE Coordinator SHALL use normal turns and existing wakeups to recover relevant older intent and occasionally revisit neglected requested outcomes. Before answering a current work-planning or next-step question, THE Coordinator SHALL perform a bounded targeted lookup for relevant saved intent, including items omitted from a partial index. It SHALL read and reconcile a relevant record and its sources before resuming its actual owed question, preserving user restrictions and pauses. The lookup SHALL use targeted reads or bounded pages without enumerating unrelated items.

Unsolicited reviews SHALL share at most one useful cue, often none, and a wall-clock cooldown. The cooldown SHALL NOT block relevant retrieval needed to answer the current question. A recently reviewed unchanged small list SHALL NOT alternate every turn. Neutral arithmetic and greetings SHALL NOT cause an additional saved-intent lookup without an actual current-input due cue. With no item due, THE Coordinator SHALL NOT add an unsolicited recital, worker nudge or wakeup. A bookmark SHALL remain a question/resumption aid rather than a commission. Saving and background scanning SHALL NOT schedule foreground work.

A cue SHALL apply only to the admitted input before its appended observation. A later input SHALL make that retained cue historical rather than renewing a review opportunity. Surfacing SHALL NOT advance explicit review. After handling the current request, THE Coordinator SHALL perform one bounded inspection of a selected current-input cue, reconcile any new evidence, and advance a useful next step already permitted by the user. When that step is a specific conversational question owed to the user, THE Coordinator SHALL give a short item refresher and ask that question without requiring the user to name the item again. It SHALL NOT substitute a generic topic-selection question or invent a pause. Waiting or quiet completion SHALL require an actual restriction, dependency or lack of a useful next step. Selection SHALL NOT require a user-facing recital or worker nudge and SHALL NOT grant execution authority.
