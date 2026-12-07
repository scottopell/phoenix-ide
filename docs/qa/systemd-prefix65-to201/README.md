# Authentic prefix-65 to prefix-201 migration fixture

Run on the authorized host with a working `gh` authentication:

```sh
uv run --script docs/qa/systemd-prefix65-to201/rehearse.py
```

The runner is deliberately macOS arm64-only. It downloads the published
`v0.12.0` and `v0.13.2-rc.38` arm64 macOS release binaries into a new,
private `TemporaryDirectory`, verifies their pinned SHA-256 digests and
`--build-identity` output, and runs **only** `--migrate-only`. The old binary
reports the source commit as the 12-character prefix `1055d42c5c28`; its pinned
published asset digest and size bind the downloaded artifact to the specified
release. The current binary reports the complete commit
`0518de34141f3e7184c96f896b36eca8670a3eab`. The older release creates the
schema-65 database itself; the fixture inserts a valid work-scope,
conversation, and message before the current release applies its migrations.
The script checks complete ordered `(version, name)` ledgers against the two exact Git source objects (target versions 1–201 except 99, 154, and 157), then checks
SQLite integrity, foreign keys, and semantic row preservation. It writes a
small evidence summary to `evidence.json`; downloaded binaries and the test DB
remain in temporary scratch and are removed automatically.

Runtime path isolation is based on
`PhoenixRuntimeEnvironment::detect()` in
`crates/phoenix-core/src/runtime_env.rs`: the subprocess receives a cleared
environment with private `HOME`, XDG paths, and explicit
`PHOENIX_STATE_DIR`, `PHOENIX_DATA_DIR`, `PHOENIX_DB_PATH`, and
`PHOENIX_TMP_DIR`. No installed config, production data, credentials, keys,
or server command is accessed. The current migration-only entry point only
opens/migrates the configured database (`phoenix_ide::migrate_database`).

## Evidence scope and limitation

This is evidence for a **real historical migration chain on macOS arm64**:
the schema-65 prefix is produced by the authentic published historical
`v0.12.0` binary, and the target schema by the authentic published
`v0.13.2-rc.38` binary. It does **not** run the Linux/systemd asset, prove
Linux behavior, or rehearse deployment/supervisor operations. A running
x86_64 systemd VM is not available on this host; do not characterize this result as an exact
systemd rehearsal. The Linux asset has separately been downloaded and checksum/ELF-checked, but has not been executed. Release SHA-256 values are pinned in the runner (also
checkable against GitHub release metadata); build identity is checked before
any migration.

The fixture’s rows are deliberately ordinary valid data, so a failure should
be investigated against this authentic prefix before being treated as proof of
an upgrade defect. This test does not synthesize a historical prefix by
truncating the current schema or invoking the current-prefix helper.


## Controller and artifact qualification

Fresh upstream `git ls-remote` identified main as `0518de34141f3e7184c96f896b36eca8670a3eab`; published tag `v0.13.2-rc.38` supplies the existing Linux payload. Downloaded bytes matched SHA-256 `fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc`; `file` identified a static-PIE x86-64 ELF, BuildID `a491eef5cceca53537892ec128bd233077973d73`. This establishes byte identity/type, not execution or runtime identity. No new release/preparation workflow is needed for this candidate.

The helper's separate candidate registry bytes are pinned to SHA-256 `2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0`. The sibling `systemd_schema65_to201` mode uses published protocol2; old published65→128, prepared65→128/protocol3 and ordinary/protocol1 admission remain intact. It routes through the existing protected preparation, both-unit fences, stop/exclusivity, pristine backup/rehearsal, durable marker and forward-only recovery. A separately selected clean controller commit is still mandatory; the application commit cannot stand in for the controller/helper source.

Validation completed in this worktree:

- `PHOENIX_CHECK_WORKERS=1 ./dev.py check --lanes devpy`: passed, 301s. This is the relevant Python lane, not an all-lanes Rust/UI check.
- Helper file: 190 tests passed. New-mode tests cover exact closed admission, authority mixing refusal, partial migration failure, same-candidate forward recovery and exact-target completion without rerun. Their subprocess/ledger simulation is sequencing evidence, not SQL migration evidence.
- Controller file: 34 tests passed, including final rerun after route-selection cleanup; exact new manifest handoff and mixed-pin refusal covered.
- `allium check specs/production-deployment/production-deployment.allium`: zero errors.
- Independent read-only adversarial review audited every protected-mode branch, exact registry Git bytes, producer/consumer protocol agreement and recovery boundaries; no concrete blocking code finding. This is not an external/hosted operational review.
- The strengthened fixture script was rerun after replacing permissive identity-prefix checks with closed exact identities, complete ledger-name checks, isolated subprocess cwd and bounded subprocess timeouts. `evidence.json` records that successful run.

## Migration audit limits and required expanded cases

The historical65 ordered ledger is an exact prefix of target201. Registered SQL constants1–65 compare textually equal, **but the base DDL changed**. Therefore `open_prefix_for_test` from the current source is not independently established as a historical65 fixture. The published historical binary is the source of this fixture instead.

The authentic populated run exercises the entire migration chain against a real historical schema, but seeds only one ordinary conversation/message/scope. It does not establish every production data shape or a complete destructive/backfill audit. The [migration source triage](migration-audit.md) identifies material transformations and concrete coverage gaps, distinguishing genuine schema65 full-chain fixtures from separately labelled intermediate-schema fixtures for features introduced after65. Earlier attachment/queue extractions must not be counted as interval coverage merely because they occur in the same source file. Prioritize eligible pending review/continuation and conversation/close history, message-origin backfill193, retirements196/197/200, sub-agent run rebuild199 and access-plan projection201. Check intentional removals against the owning normative requirements rather than counting all row changes as preservation failures. Neither source triage nor populated migration201 unit coverage substitutes for expanded historical end-to-end evidence.

## External gates — not live-ready

1. Qualify the **exact published Linux x86_64 payload**, its full embedded identity and pinned registry, on the authentic populated65 fixture, with complete ledger/integrity/FK and expanded semantic assertions. macOS evidence cannot discharge this gate.
2. Select and record the final clean full controller commit containing this change, and independently extract/hash its helper. Preserve application/asset/registry/controller identities separately. If the selected target changes, reassess that exact target; this route does not admit moving main/latest.
3. Use a disposable real Linux x86_64 systemd host/VM with disposable paths and the actual service-user permissions/tools. Prove success, pre-marker interrupted recovery of only an unchanged predecessor, post-marker partial failure, reboot while both service and socket are persistently inhibited, attempted socket activation staying fenced, explicit exact-candidate-only recovery, exact-target finalization without rerun, and tamper/dependency failures staying stopped/inhibited/claimed. Retain backup, marker, unit state, transaction and recovery evidence outside build output.
4. Independent review/required hosted checks and Ember's separate final host admission remain necessary. No Homelab access or installed-instance modification, deployment, publishing, merge, privilege change or network exposure occurred in this assignment.

The existing ARM Lima harness and wrapper candidates cannot qualify this x86_64 payload or disrupted reboot fences. Unavailable infrastructure is a blocker, not a skipped passing test. Do not spend the live upgrade on RC4 as an intermediate hop: no qualified128→201 onward route was found.
