# Reusable target-202 rehearsal delta — offline preparation only

## Boundary

This is an additive preparation note, not a release recipe, admission change or qualification receipt. Existing target-201 recipes, pins, fixtures and immutable receipts retain their exact meaning. Do not run the frozen201 suite to claim202 coverage. No real Linux replacement identity is filled in here; published RC38 remains CPU-incompatible and is not a Homelab deployment option. Exact binary, CPU and real-systemd checks are pending a real approved asset and separately authorized execution.

Inspected source: integration head `52495d0051d2c97a3753eab205ebe24a997ad29f`, including main `e92e26418bfff0112fd5df9e0935e042ecb7943b`. Normative behavior: REQ-SA-012 in `specs/subagents/requirements.md`, continuation rules in `specs/subagents/subagents.allium`, rationale ADR364. If the eventual release has later migrations, inspect its actual registry rather than assuming202 is its terminal target.

## Actual transition

Migration202 `subagent_successor_parent_access.sql` creates view `sub_agent_continuation_parents` and replaces trigger `sub_agent_runs_validate_insert`. It does not add stored columns, rewrite child parents or backfill rows. The view resolves an eligible current parent within the delegating ProductConversation while preserving the spawning parent. Ordinary successor access requires the exact active owned WorkScope/current authority; the inline Coordinator path remains filesystem-free. The replacement trigger keeps initial admissions tied to the spawning parent, but allows eligible successor continuation admissions with an accepted, resumable predecessor and exact authority. It retains the unqualified parallel-writer exclusion.

The actual observable delta is therefore **unchanged persisted provenance/data plus changed authorization of subsequent writes**, not merely MAX(version)=202 or existence of a view.

## Reuse and missing coverage

Reuse these upstream tests instead of copying their fixtures into the historical65 recipe:

- `sub_agent_lifecycle::tests::repeated_parent_handoffs_keep_spawn_provenance_and_exact_delivery`: repeated handoffs, exact invoking-call delivery, original spawn provenance, replay.
- `sub_agent_lifecycle::tests::ordinary_successor_needs_the_exact_active_owned_scope`: foreign owner, archive and changed-scope refusal.
- `sub_agent_lifecycle::tests::coordinator_head_inherits_its_filesystem_free_research_child`: Coordinator authority without filesystem inheritance.
- `sub_agent_lifecycle::tests::restart_answers_inherited_run_at_the_successor_call_and_resumes_it`: startup reconciliation after `reset_all_to_idle`, interrupted-run receipt/acceptance and queued `StartupParentAction::Resume`. This test does not close/reopen a database or execute the queued resume.
- Runtime `successor_parent_receives_continuation_after_repeated_handoffs` in `crates/phoenix-ide/src/runtime/executor/native_spawn/tests.rs`: actual runtime delivery across handoffs. This is not replaced by a direct SQL insertion test.

The missing explicit transition regression is `migrations::tests::migration_202_preserves_201_runs_and_admits_successor_parent`. It creates a genuine201-prefix database with the repository migration runner; seeds only benign synthetic parent/child/foreign conversations and an accepted completed run; creates the parent successor with the ordinary continuation API. The201 trigger rejects successor and foreign continuation inserts. The actual pending202 registry entry then applies once. Snapshots of conversation provenance/state and all batch/run columns must remain equal. The new view exposes only the eligible successor, the foreign parent still fails, and an eligible continuation INSERT succeeds with persisted successor/predecessor routing linkage while the original child parent remains unchanged. This is direct SQL on the migrated in-memory database, not application API admission, actual message delivery or reopen/runtime execution. Integrity/FK checks and a second pending pass of zero complete the assertion. The preservation snapshots cover selected conversation provenance/state columns and all enumerated batch/run columns, not whole messages/ProductConversation/WorkScope tables. This supplements, rather than replaces, upstream application/startup tests and leaves real migrated-binary reopen/continuation delivery pending.

## Offline execution and limits

Use Cargo offline mode and one build worker for the focused migration test and reused DB tests. No server, model call, network probe, guest or CI build is needed. A successful local test is source-level SQLite/API evidence, not execution of a published binary. Record exact source/diff, command, toolchain, exit status and test names; do not call an unexecuted runtime test passed. No test fabricates202 by deleting/stamping the migration ledger or replaying202 against a current-schema approximation.

### Observed local result

The explicit migration transition regression and all four reused DB tests listed above passed in separate exact-name offline invocations (five tests total), with one build worker. `cargo fmt --check -p phoenix-db` and `git diff --check` passed. [target202-offline-test-results.txt](target202-offline-test-results.txt) records test names, outcomes, toolchain and exact tested source hashes. The separate runtime delivery test was not executed. Independent read-only review found no implementation blocker; its evidence-scope corrections (direct-SQL routing versus actual delivery, startup reconciliation versus reopen) are reflected above.

## Exact receipts to bind after an approved Linux asset exists

Retain one coherent inventory for the actual run, not guessed digests or substituted version text:

1. **Release identity:** tag, fully resolved source commit, release/asset IDs and names, downloaded executable size/SHA256, debug companion size/SHA256 and BuildID pairing, build provenance/workflow identity, target architecture and libc/CPU baseline evidence. Confirm the exact downloaded bytes run on the required no-AVX baseline; embedded version text is insufficient.
2. **Registry:** ordered version/name list from that exact binary/source; its digest and exact count/holes; migration202 SQL digest and presence; terminal target from the real registry. Target202 alone implies199 entries only if the actual registry is exactly the old198-entry201 registry plus202—verify, never assume. A later target requires additional delta inspection.
3. **Controller inputs:** exact controller source commit, dev.py/helper/harness/validator/fixture hashes and unchanged-source comparison to the201 test. Record separately any approved production-admission/contract update. The existing fixed201 route cannot be relabelled202, nor can a TEST ONLY helper rebind establish production trust.
4. **Source fixtures:** authentic65 source identity/registry and reproducible synthetic seed manifest; an independently identifiable genuine201 boundary for the202-specific transition; SQLite/schema/ledger digests, synthetic row IDs, before-row snapshots and fixture-code hash. Preserve the fixture's messages, batches/runs, parent/product/scope ownership and original spawning linkage. Separate fixture-only writes from migration writes.
5. **Transition results:** real candidate argv/stdout/stderr/exit; ledger before/after with exact version/name equality; schema view/trigger definitions and hashes; unchanged stored-row snapshots; integrity/FK results; old201 successor rejection versus202 successor acceptance and foreign/scope/archive refusals. Capture run ID/predecessor, original spawning parent, exact new invoking transcript/tool call, delivery and acceptance receipts. Reopen and continue normally, then prove no duplicate instruction/result/run on exact retry and second migration pass has no pending work.
6. **Lifecycle/recovery:** the existing source.sqlite/source-proof.json/rehearsal.sqlite/rehearsal-proof.json and migration_started evidence, candidate/helper/config binding, state/fence inventories, stopped production-listener refusal and causal fresh inhibited-condition traffic checks, reboot IDs, prefix interruption/repair boundaries, fresh-process CLI invocation and its own claim cleanup. Execute only after actual new target support and release binding are reviewed; reuse the201 case design, not its receipts as evidence for new bytes.
7. **Retention:** original guest reports and terminal logs, host run/job identity, original artifact digest, before/after checksum inventory and explicit limits on unavailable original DB/proof objects. Prefer retaining the synthetic DB/proof objects for independent re-query. Keep all evidence outside build output. Source-level tests and real candidate/systemd results must remain separately labelled.

Pending: approved published compatible Linux bytes/provenance, exact registry and production contract decision, candidate migration/CPU run, actual runtime/restart journey under those bytes, and target-specific real-systemd/controller qualification. Preparation supplies no publication, deployment or host-admission permission.
