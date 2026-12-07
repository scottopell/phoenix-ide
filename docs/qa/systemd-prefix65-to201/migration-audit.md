# Prefix-65 → 201 migration source triage

## Scope and evidence boundary

Candidate source: `0518de34141f3e7184c96f896b36eca8670a3eab`.
Historical binary source: `1055d42c5c28e146676c789e6ddc8fb6486ecba9`.
The candidate registry has 198 entries through 201, with holes 99, 154 and
157. Its historical prefix contains 65 entries, leaving 133 migrations in
this interval. Exact ordered identities and the registry digest are checked
by `rehearse.py`; migration names/counts alone are not a safety proof.

This document records source-level risk triage, not a complete data-preservation
audit or execution of every migration-specific test. An independent source
review inventoried the interval; parent review checked the dispatcher and the
specific late transformations described below. Neither review establishes
correctness for every legal historical row shape.

The recorded real-binary run uses published **macOS arm64** binaries. The old
binary creates a genuine schema65 database; the fixture adds one ordinary
conversation, message and work scope. The candidate reaches the exact complete
target ledger with integrity/FK checks and preserves those simple values.
This is minimal populated SQL-chain evidence, not Linux/systemd acceptance or
broad historical-data coverage.

## Execution model

Source anchors are in `crates/phoenix-db/src/migrations.rs`:

- `MIGRATIONS` defines the exact registered sequence.
- `run_migration_list_observed` runs lineage preflight and chooses pending
  migrations by ledger membership, not a maximum-version watermark.
- `apply_pending_migration` dispatches specialized runners before the generic
  SQL-body-plus-ledger transaction. Specialized runners require their own
  transaction/FK/error-path review; generic transaction behavior cannot simply
  be assumed for them.
- `apply_migration_body` includes additional specialized behavior, including
  migration196's recorded-close-leftover logging before removal.

Protected controller admission separately requires the exact complete source
ledger. A sparse ledger accepted by an internal migration primitive is not an
admitted protected upgrade source.

## Material transformation families

These are prioritized source anchors and questions, not an exhaustive list of
all changes or a claim that every family contains schema65-populatable tables.

| Interval / anchor | Data sensitivity and required assertion |
|---|---|
| 68/69, `retire_commission_review` | Decode/rewrite retired review state and reconcile settlements. Exercise applicable historical pending states and carried tool messages; distinguish explicit malformed-input failure from intended normalization. |
| 70–95, product lifecycle and close-resource migration families | Seed eligible historical conversation/parent/continuation/close data and assert derived ownership, history and lifecycle projection, not merely surviving conversation counts. |
| 94, `enforce_monotonic_message_sequences` | Check chronology and sequence handling with multiple historical messages. Invalid duplicate/nonmonotonic variants belong in separately labelled refusal fixtures only if the historical schema can represent them. |
| 98, `retire_invalid_continuation_dispatch_intents`; 100–113 continuation families | Assert precisely which transient records are retired and which historical relationships survive. Do not treat intended deletion as ordinary preservation. |
| Specialized dispatch including 119/121/127/132/133/137/138/156/158/162/171 and 179–190 | Review transaction/FK restoration and failure behavior on relevant intermediate states. Many feature tables are introduced after65 and cannot be populated in a genuine65 starting fixture. |
| 149, `product_creation_image_retirement.sql` | Adds replay-identity/retirement tables and a product-delete trigger that removes image bytes. Test trigger behavior and retained identity on an applicable intermediate schema; this is not evidence of unconditional image deletion during upgrade. |
| 193, `MIGRATION_193_BACKFILL` / `run_migration_193` | Infers `sub_agent_task` message origins and rewrites schema/guards. Compare matching and nonmatching message provenance and verify content/order preservation. |
| 196, `drop_close_attempts` / `drop_close_attempts.sql` | Logs recorded attempt summaries and a bounded set of leftovers before dropping close-attempt structures. A query error propagates; logging is not preservation of every dropped row or proof that no external resource remains. Assert intended retirement and retain operational evidence separately. |
| 197, `retire_fork_proposals.sql` | Changes pending fork proposals to dismissed and sets resolution time. Assert pending versus already-resolved semantics, not unchanged status. |
| 199, `subagent_continuation.sql` | Rebuilds sub-agent runs with `INSERT ... SELECT` and new identity/lifecycle constraints. Assert existing runs and relationships survive on an authentic applicable intermediate schema. |
| 200, `retire_suggest_capability.sql` | Drops `suggest_capability`. Verify this intended retirement against the owning contract; an integrity check cannot establish application-level acceptability. |
| 201, `conversation_access_plan.sql` | Copies each execution route's connection into `conversations.access_plan`, drops the route table, and adds access-plan columns to creation jobs and usage/metrics. Assert exact non-default route projection and no-route behavior. |

Migration97 defines `sub_agent_execution_routes.conversation_id` as a primary
key and requires nonempty connection values. Duplicate routes for one
conversation are therefore not a legal constrained intermediate fixture; do
not invent a migration201 ambiguity by bypassing that schema. Migration201's
other new access-plan columns are not populated by its route-copy statement;
the fixture should assert their actual specified values rather than presume
a backfill that the SQL does not implement.

The registry and included SQL contain intentional drops, rewrites, backfills,
and lifecycle changes. Full ledger equality, `integrity_check`, and
`foreign_key_check` do not establish semantic preservation of these families.
Existing successful minimal evidence must not be described as such a proof.

## Bounded next fixture work

Use two explicitly separate fixture classes:

1. **Historical65 → exact target full chain.** Start with the authentic old
   binary, inspect its actual schema, and seed only fields/tables that exist
   there. Prioritize multiple message/tool rows, eligible pending review and
   continuation states, parent/child conversation history, non-default work
   scopes and eligible close records. Check row values, identities, ordering,
   lifecycle transformations and intended retirements. Run valid fixtures
   separately from migration-defined malformed-input/refusal cases. Do not
   truncate the current ledger or use changed current base DDL as historical65.
2. **Applicable intermediate schema → exact target.** To exercise tables
   introduced after65 (execution routes97, sub-agent lifecycle106, creation
   images and later close/goal/federation/Slack families), use an authentic
   intermediate producer or a separately justified staged migration harness.
   Record that producer/schema/ledger and stage precisely. Populate valid
   non-default rows, then assert transformations such as route projection201,
   run rebuild199 and retirements196/197/200. Such results supplement, not
   replace, authentic65 full-chain evidence. Do not claim a single65 seed
   directly populates later-created tables.

For JSON-related test cases, first identify the migration that actually reads
that field and confirm it lies in this interval. Earlier attachment/queue/mode
extractions are not automatically exercised by prefix65→201; scanning the
whole migration source for `json_each` is not interval coverage. Add malformed
JSON or incomplete objects only where the historical schema permits them and
the intended abort/normalization policy is known.

For each applicable custom runner, test a controlled failure and reopening
against its actual transaction boundary. Operational post-marker partial
migration recovery is a separate controller/systemd test: it must retain the
claim and fences and continue only with the exact candidate, never restore or
start the predecessor.

## Outstanding qualification

Expanded populated cases above have **not** been executed by this audit.
The exact Linux x86_64 payload has been downloaded and byte/type checked, not
executed. Real Linux/systemd success, interruption, persistent service/socket
fences across reboot, ownership and exact-candidate recovery remain unperformed.
See [the evidence README](README.md) for exact artifacts and the operational
acceptance matrix. The task remains blocked and the PR remains draft.
