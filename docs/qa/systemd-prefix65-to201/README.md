# Authentic prefix-65 to prefix-201 migration fixture

## Run and receipt boundaries

On macOS arm64 or native Linux x86_64 with authenticated `gh`, run:

```sh
PHOENIX_PREFIX65_EVIDENCE=/tmp/prefix65-expanded-evidence.json \
  uv run --script docs/qa/systemd-prefix65-to201/rehearse.py
```

Use a separate evidence output: tracked `evidence.json` is the **older minimal macOS receipt**, not the expanded Linux receipt, and must not be overwritten or relabelled. Downloaded binaries and databases normally remain in private temporary scratch and are removed automatically. The fixture runs only build-identity and migration-only entry points, not a server or deployment.

The historical published `v0.12.0` binary creates schema65 itself; valid synthetic historical rows are then inserted before the exact published `v0.13.2-rc.38` binary migrates it. This is not a truncated current schema or a current-prefix helper fixture. The script checks complete ordered `(version, name)` ledgers against exact Git source objects, target versions1–201 except99/154/157, SQLite integrity, foreign keys and explicit semantic assertions.

Runtime isolation follows `PhoenixRuntimeEnvironment::detect()` in `crates/phoenix-core/src/runtime_env.rs`: a cleared subprocess environment supplies private HOME/XDG paths and explicit `PHOENIX_STATE_DIR`, `PHOENIX_DATA_DIR`, `PHOENIX_DB_PATH`, and `PHOENIX_TMP_DIR`, with isolated cwd and bounded subprocess timeouts. No installed configuration, production database, keys or server command is needed.

## Immutable application and artifact identities

These pins describe the tested releases, not moving main/latest and not a replacement candidate:

- Historical application: `1055d42c5c28e146676c789e6ddc8fb6486ecba9`, version `0.12.0`. Its historical identity output may use `1055d42c5c28`; pinned asset bytes bind that prefix to the release.
- Target application: `0518de34141f3e7184c96f896b36eca8670a3eab`, version `0.13.2-rc.38`, with full embedded identity required.
- Linux historical asset SHA-256: `91f8fbc78024cae50142b3e9b3a9c7be30e7f700ccc8421e67556c108781293a`.
- Linux rc38 asset SHA-256: `fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc`; static-PIE x86-64 ELF, BuildID `a491eef5cceca53537892ec128bd233077973d73`.
- Target registry source SHA-256: `2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0`,198 entries ending at201. Registry gaps are exact reviewed entries, not inferred from a maximum.

The macOS release pins remain in `rehearse.py`. Application source, payload bytes, registry source, qualification fixture source, and controller/helper source are distinct authorities. A separately selected clean full controller commit and independently extracted helper hash remain mandatory; the application commit is not controller provenance.

## Verified migration evidence

The expanded Linux migration-only job passed on a **native AVX-capable runner** at qualification source `5bd1bea8ed58837235a95e62924f9f5b6b494902`:

- [Hosted run47833037152, job146676879446](https://github.com/scottopell/phoenix-ide/actions/runs/47833037152/job/146676879446), with uploaded source-hashed migration receipt.
- Authentic historical schema65 creation and complete target ledger/integrity/FK checks passed.
- Ordinary ordered user/agent/tool payloads, IDs, sequences, conversation/title/work-scope preservation passed.
- Pending review retirement68 produced the linked terminal transcript and settlement; migration69 preserved exactly one settlement.
- Proposal states at197 passed: pending intentionally dismissed, existing non-pending states/references/timestamps preserved.
- Bounded pending-close obligation/member/scope retirement196 passed, preserving the root conversation and work scope.
- Two actual failed migration68 attempts passed the atomicity assertions: committed prefix67 remained, review state/messages were unchanged and migration68's settlement schema was absent. This is custom68 transaction rollback, not whole-startup rollback or supervisor recovery.

The newer authentic native Mac resource-fixture pass (`/tmp/prefix65-resources-worker.json`, SHA-256 `072aa1b323e036b5db0e18825782f78ed1571fc3a6ea05ee6bc6ce96fc867aff`) additionally verifies inspection/aggregate, sealed expected inventory, `needs_repair` residual worktree and retired browser proofs, removal of all Close relations by196, and retained roots/scopes/open state/paths. Missing synthetic-path identity/fingerprint are deliberately NULL after target startup reconciliation, not fabricated continuity. The initial identity assertion failure was a fixture contract mismatch, not a product bug. Its exact four source hashes and receipt provenance are listed in [fixture coverage](fixture-coverage.md); the receipt is a local harness pointer, and the tracked older receipt is narrower. Do not transfer the exact5bd hosted pass to later fixture/workflow edits or an unbuilt replacement. See [fixture coverage](fixture-coverage.md) for assertion details.

## CPU compatibility — rc38 is a hard no-go on J4125

Native AVX runner success does **not** qualify the reported Intel J4125, which lacks AVX. The coordinator's fault evidence identifies `sqlite3_config + 288`, ELF VMA `0x1adcf6f`, bytes `c5 fe 6f 00` (`vmovdqu`). The [static CPU audit](cpu-compatibility-audit.md) independently verifies that exact symbol/address/instruction in checksum-matched server/debug assets, and non-dispatched AVX on ordinary SQLite database-opening paths. It did not independently collect the kernel/core evidence. Successful `--build-identity` is not a database-path compatibility test.

The baseline release-workflow correction is **source-only**: it does not repair immutable rc38 bytes or establish a compatible candidate. The isolated no-AVX KVM reproduction **passed** at exact qualification head `78978b06268cd44a541957028d32b27403e1740f`: [run47836483520/job146688814281](https://github.com/scottopell/phoenix-ide/actions/runs/47836483520/job/146688814281) succeeded (the overall run was cancelled). Retained [serial evidence](receipts/noavx-78978b062/kvm-cpu-probe-serial.log) verifies no AVX/AVX2/BMI1/BMI2, successful identity output and the expected rc38 migration SIGILL/exit132. This is a successful reproduction of incompatibility, not candidate qualification. The branch-only baseline workflow fixes context handling and replaces its invalid uv action pin with verified v7 `94527f2e458b27549849d47d273a16bec83a01e9`; its hosted build/run remains pending, not a successful compatible candidate. New payload/receipt provenance, exact identity, CPU execution and migration evidence must be established separately before any replacement admission; do not broaden the pinned protected route silently.

## Exact baseline candidate — migration path verified

At clean source `2da55e5c055614903922e43ead6c277839c1de60`, [run47840947541/job146704125407](https://github.com/scottopell/phoenix-ide/actions/runs/47840947541/job/146704125407) passed the nonpublishing build and isolated no-AVX guest test. The earlier pending-build observation above is superseded by this result; published rc38 remains incompatible and unchanged.

- Candidate payload SHA-256: `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`.
- BuildID: `efc8aeb21834b051444704d9854560d9ca21ce67`; debug mate SHA-256: `66059539ae9cac941f437bf75700afdb763accd2d03e3e3469f8a91aafa0af9a`.
- Embedded version is `0.13.2-rc.38`, but full source SHA is **2da55…**, not published rc38's **0518…**. Version equality is not release identity. These independent bytes are not admitted by either protected published201 or prepared128 route.
- The guest verified absence of AVX/AVX2/BMI1/BMI2, reproduced pinned rc38 SIGILL, then ran the candidate on a fresh authentic schema65 copy: exit0, complete198-entry version/name ledger through201, integrity/FK and ordinary/historical/Close fixture assertions passed. QEMU exited0 after normal poweroff; no reboot or server startup was tested.
- Downloaded payload/debug/identity hashes were independently compared with the build manifest; the guest build manifest was byte-identical and its semantic report bound the same payload/source. Retained [receipts](receipts/baseline-2da55e5c/) include full compiler/package provenance, guest serial output and semantic ledger. The separate [native Linux expanded-resource receipt](receipts/linux-resources-2da55e5c.json) passed at the same exact fixture source.

Retrieve the binary/debug artifacts with `gh run download 47840947541 -n baseline-linux-candidate-2da55e5c055614903922e43ead6c277839c1de60`; guest artifact name is `baseline-linux-guest-2da55e5c055614903922e43ead6c277839c1de60`. Hosted retention is14 days; no binary is committed here. This proves the exercised migration path, not every executable path, a reproducible build, or production readiness. The guest overlay was removed, so the receipt cannot support later queries of additional migrated rows.

Production admission still needs an exact compatible replacement from the trusted release path and distinct clean controller/helper provenance. [PR1426](https://github.com/scottopell/phoenix-ide/pull/1426) isolates the minimal release CPU-baseline fix from this draft migration route. `prepare-main` produces desktop artifacts, not a Linux candidate; the normal tagged Release remains the existing trusted Linux path. Reusing the old prepared128 receipt shape or substituting candidate bytes under rc38 pins is not an acceptable shortcut.

## Test-only real-systemd lifecycle rehearsal

`guest_lifecycle.py`, `kvm_lifecycle_probe.sh` and the `qualify-systemd-lifecycle.yml` workflow exercise the frozen **2da55** PR artifact as test input only. A private imported helper module binds that exact identity; production helper admission is unchanged. Controller/harness source is recorded separately from the frozen application source. Six sequential fresh networkless Ubuntu22 KVM guests exercise real systemd service/socket units, service-user execution, cutover, orderly reboot checkpoints and post-reboot refusal faults. No local VM, shared filesystem, guest credentials or production instance is involved.

The initial [run47849683516](https://github.com/scottopell/phoenix-ide/actions/runs/47849683516) at controller `4f993296f6b947f72b7a18d7e14b66f7967839b8` **failed overall**: cutover and post-marker completed-migration recovery reports passed, but the pre-marker final receipt was missing. Normal QEMU exit and two boot export markers did not qualify that case. The dedicated non-TTY virtio channel corrected reboot receipt loss in [run47851838449](https://github.com/scottopell/phoenix-ide/actions/runs/47851838449), but that run **also failed overall**: both reboot reports passed while cutover timed out without a report. Bootstrap and exporter were opening the same exclusive port concurrently. Retained bytes and checksums are in [`receipts/lifecycle-b4f013e4a/`](receipts/lifecycle-b4f013e4a/).

[Run47857171390](https://github.com/scottopell/phoenix-ide/actions/runs/47857171390) at controller `f76b69b8b1f337acf7d619cf720c4b890ff96cc2` gives the exporter sole ownership of that port and **passed all three cases**. Downloaded receipts were independently checksum-verified; helper/harness SHA256 values match the named controller's source bytes. Retained reports, console/journals, bindings and original inventory are in [`receipts/lifecycle-f76b69b8b/`](receipts/lifecycle-f76b69b8b/). Cutover and completed-migration finalization each validate the exact 198-entry ledger, `integrity_check=ok`, no FK violations and selected semantic assertions. Pre-marker recovery preserves the exact stopped schema65 database digest/ledger and restores predecessor health. Both reboot cases require distinct actual boot IDs and manual start refusal for both persistent fences before recovery. Local devpy at this source passed229.2s; focused24 lifecycle tests passed. This is test-only qualification, not proof that the production route accepts a compatible artifact.

The baseline fix merged as PR1426 to main `60b6ff7fb0e81ab0d85e7e96ee5ab12ac96adaf0`. The separately authorized [version-only rc.39 PR1427](https://github.com/scottopell/phoenix-ide/pull/1427) was opened at `a6a008c80eb0c3a4fb68102181f03ba9ddfdc032` on that exact base. Opening it does not authorize its merge/publication or provide replacement release bytes.

A passing post-marker case proves reboot after the complete target ledger, exact-target recovery without calling the migration function again, persistent fences, and manual socket/service start refusals. It is **not** partial-prefix migration failure or power-loss qualification. That passing run injects no traffic-driven socket activation or retained-helper/config/dependency fault. The harness calls helper functions directly and explicitly releases the terminal claim, so it does not qualify CLI orchestration or automatic claim cleanup. Those limitations remain separate acceptance gates; unit tests do not discharge them.

A subsequent harness extension adds three separate completed-target post-marker reboot refusal cases: retained helper checksum tamper, harmless installed environment byte drift, and unavailable actual `lsof` after executable-mode removal. Each starts with verified intact backup/rehearsal evidence and records its one fault, fault-specific durable `current_forward_failed`, unchanged database/marker/proofs/candidate, exact retained claim/inhibits and stopped units. Refusal cases deliberately do not release the claim or repair the fault. [Run47864590390](https://github.com/scottopell/phoenix-ide/actions/runs/47864590390) at exact controller `0f4e17ab04fd783fc092334ab8c29dc06c8dff7b` passed all six cases. All61 downloaded inventory entries were independently checksum-verified before and after retention; reports match exact Git helper/harness hashes. Original receipts and detailed scope are retained in [`receipts/lifecycle-0f4e17ab0/`](receipts/lifecycle-0f4e17ab0/). The three faults were injected after real completed-target reboot and intact-fence verification, not before reboot. Trusted in-process recovery refused each fault while every recorded baseline field remained unchanged and no further migration-function call occurred. This closes these specific test-only fault cases, not fresh-process retained-helper/CLI recovery, partial-prefix replay, traffic-driven activation or production admission. The six guests remain sequential and networkless with the same immutable TEST INPUT and per-guest 20-minute cap; workflow ceiling is 140 minutes to retain failure evidence even at all six caps. No production admission changes accompany the extension.

## Controller and helper evidence

The sibling `systemd_schema65_to201` mode uses published protocol2; published65→128, prepared65→128/protocol3 and ordinary/protocol1 admission remain separate. It reuses protected preparation, both-unit fences, stop/exclusivity, pristine backup/rehearsal, durable marker and forward-only recovery.

Previously completed validation:

- `PHOENIX_CHECK_WORKERS=1 ./dev.py check --lanes devpy`: passed,301s; not an all-lanes Rust/UI check.
- Helper190 tests and controller34 tests passed, including exact closed admission, mixed-pin refusal, partial migration failure, same-candidate recovery and no-rerun finalization. These subprocess/ledger simulations prove sequencing, not actual SQL or systemd behavior.
- `allium check specs/production-deployment/production-deployment.allium`: zero errors.
- Independent read-only adversarial source review found no concrete blocking finding; not an external operational review.

## Remaining data and infrastructure limits

The historical65 ordered ledger is an exact target prefix and registered SQL constants1–65 compare textually equal, **but base DDL changed**. Current `open_prefix_for_test` is not independently established as an authentic historical65 fixture. The [migration source triage](migration-audit.md) is not a complete destructive/backfill audit.

Expanded cases do not cover every production shape. Close retirement resource/inspection/sealed-inventory proofs now have the bounded authentic native Mac coverage above, not full lifecycle coverage. Leftover logging remains unobservable in migrate-only without a tracing subscriber. Quarantine/admin cases require intermediate-schema fixtures because those tables postdate65. Message-origin backfill193, retirements200, sub-agent rebuild199 and access-plan projection201 need their own appropriate assertions. Features introduced after65 require explicitly labelled intermediate-schema fixtures, not fabricated historical rows. Earlier attachment/queue extractions do not count as interval coverage. Check intentional removals against normative requirements.

Initial hosted KVM probing confirmed API12 with existing root access; nonroot access returned EACCES, without permission changes. The later isolated guest reproduction above has now run; it is CPU-failure evidence, not protected deployment/systemd qualification. An official dated Ubuntu22.04 amd64 image is available at `https://cloud-images.ubuntu.com/releases/jammy/release-20261109/ubuntu-22.04-server-cloudimg-amd64.img`, SHA-256 `77d19e53656f87c95f1f6c6be59c789083b3f77fa08f9d88011ee04085c61f87`; the isolated no-AVX guest and all three test-only real-systemd lifecycle cases above have passed. Trusted replacement admission and the explicitly uncovered matrix cases remain open. Image availability and KVM API access alone do not qualify that matrix.

The local macOS arm64 host's ARM Lima/wrapper harness cannot qualify this payload. No local x86_64 VM is running; TCG cost and memory pressure preclude treating local emulation as the fallback. Resource estimates/inventory in [infrastructure assessment](infrastructure-assessment.md) are planning observations, not reserved capacity or current guest execution evidence.

## External gates — not live-ready

1. Establish an exact authenticated **CPU-compatible** Linux candidate, receipt/run association and registry, then rerun authentic expanded migration cases on those bytes. rc38's AVX-runner pass cannot discharge J4125 admission.
2. Select the final clean exact controller commit and independently hash its helper. Keep application/asset/registry/controller/fixture identities separate. Any new target requires explicit reassessment; no moving main/latest admission.
3. On disposable real Linux x86_64 systemd with actual service-user permissions/tools, prove success, pre-marker interrupted recovery of only an unchanged predecessor, post-marker partial failure, reboot with both service and socket persistently inhibited, attempted socket activation staying fenced, explicit exact-candidate-only recovery, exact-target finalization without rerun, and tamper/dependency failures staying stopped/inhibited/claimed. Record exclusive DB ownership, backup, marker, unit state, transaction and recovery evidence outside build output. Migration-only rollback is not this recovery matrix.
4. Independent review, required hosted checks on the selected exact head and Ember's separate final host admission remain necessary. No Homelab or installed-instance operation is authorized by this evidence.

Do not spend the live upgrade on RC4 as an intermediate hop: no qualified128→201 onward route was found. Unavailable infrastructure and unrun candidate builds are blockers, not skipped passing tests.

### Additional disposable coverage awaiting guest receipts

The eight-case extension adds `migration68-repair-replay` and `postmarker-cli-recovery`. The former injects the existing malformed review fixture **after** the durable live migration marker, requires the actual frozen candidate to fail at migration68 with exact prefix67, reboots with unchanged stopped DB/ledger, explicitly deletes only the labelled fixture conversation/scope, then replays forward. This is deliberate test-data repair, not evidence of recovery from arbitrary unchanged data or power loss.

Both new cases execute `recover-current --manifest` in a fresh process from the transaction's exact staged `helper.py`. Before staging, a separate TEST ONLY helper copy has precisely the frozen candidate source/hash constants rebound; reports retain original/copy/staged hashes, rebound names, argv and CLI output. The CLI itself must release its terminal claim; the harness does not assist these cases. This qualifies a test-only retained CLI path, never production published provenance.

Interrupted cases also send real TCP traffic while fenced at checkpoint and after reboot. The stopped installed listener must reject connections. A temporary test-only socket targets the installed service; accepted TCP traffic must cause a fresh false service condition evaluation while MainPID stays0 and production units remain stopped. The probe retains before/after monotonic condition timestamps and verifies the effective unit source has the exact persistent false condition; structured `systemctl show Conditions` formatting is not assumed. Temporary trigger units are removed. This is actual dependency activation against the inhibited service, not traffic received by the stopped production socket.

Local tests and hosted receipts must be reported separately. Production helper/admission is unchanged; the published incompatible rc38 route is still not shippable. The earlier six-case receipts do not prove these additions.

### Eight-case attempt: host diagnostic assertion failure

[Run 47886673295](https://github.com/scottopell/phoenix-ide/actions/runs/47886673295), controller `c7293e3f2728f73b4c3404339d6dfc61027642da`, **failed**. Seven host-exported case reports passed; the partial-prefix guest emitted a passing terminal report but the host rejected its actual migration-68 diagnostic because the parser expected a nonexistent shorthand string. The unchanged raw evidence, original 78-entry checksum inventory and independent source/semantic review are retained in [receipts/lifecycle-c7293e3f2](receipts/lifecycle-c7293e3f2/README.md). No missing host report has been synthesized there.

The parser correction requires the actual conversation-specific migration-68 decode diagnostic; regression fixtures now use the real stderr and reject the old shorthand or a zero migration exit code. Reprocessing copied logs with the corrected validator accepts all eight terminal receipts, without changing the originals. This static reprocessing is not a successful hosted rerun. A fresh exact-controller guest qualification remains required. Production helper/admission remains unchanged.

### Verified eight-case test-only lifecycle

[Run 47892855348](https://github.com/scottopell/phoenix-ide/actions/runs/47892855348) passed at exact controller `dd1ee05730a5cc07957af7fe8cc5528b2de2145e`. All eight reports match their terminal serial reports. All **79 original inventory entries** were independently verified before/after unchanged retention in [receipts/lifecycle-dd1ee0573](receipts/lifecycle-dd1ee0573/README.md); helper/harness/payload source hashes match exact Git objects. Application bytes remain frozen TEST INPUT2da55, not published rc38.

The partial-prefix case records actual candidate migration68 exit1, exact prefix67 checkpoint, real reboot, explicit labelled fixture-data repair with unchanged ledger, then fresh-process retained CLI forward commit. Both CLI cases enforce their own claim release. All four committed reports match the exact198-name registry through201 and report integrityok/FK[]/fixture semantics verified. Seven interrupted cases record distinct boot IDs and14 fresh failed service-condition evaluations under accepted controlled test-socket traffic, while the production listener refuses connections and production units remain stopped.

Independent adversarial review found the hosted host-parser traffic block excluded fault cases even though the guest executed their checks. A parser-only follow-up moves unchanged assertions outside that branch and tests all three fault cases at both boundaries against missing traffic, accepted production traffic, stale timestamps and active service. The fixed parser accepts all eight temporary copied real receipts; independent review reproduced rejection of six missing-boundary mutations. **That local replay is not a new hosted guest run.** Guest/helper source hashes are unchanged;35 focused lifecycle tests and devpy lane228.7s pass. Detailed hashes, source-bound checks and limits are retained with the receipts.

Exact dd1ee macOS app47892855313 passed; normal CI47892855452 was still running when this record was prepared. The evidence/parser follow-up must report its own checks separately. Earlier c729 normal CI was superseded/cancelled, not passed. Published replacement provenance, full controller orchestration and final host admission remain open; PR1423 stays draft/task blocked/no shipment. Orderly reboot, explicit synthetic-data repair and a test-only dependency socket do not establish power-loss recovery, automatic user-data repair or acceptance on the stopped installed socket.

### Later hosted failure and disposable socket correction

[Run 47897561134](https://github.com/scottopell/phoenix-ide/actions/runs/47897561134) **FAILED** at controller `550f4a83348bbffa9d7fe31d6e8514f9b8212c81`: seven case reports passed, but postmarker aborted after reboot, before recovery, because the temporary activation listener recorded no successful TCP connection. The original 78-entry inventory and raw failure receipts are retained unchanged in [receipts/lifecycle-550f4a833](receipts/lifecycle-550f4a833/README.md). No missing postmarker report was synthesized. The earlier dd1ee success does not transfer to this head.

The journal shows rapid repeated failed-condition checks, consistent with unread Accept=no readiness retriggering the deliberately inhibited service. The temporary socket's final Result was not captured, so trigger-limit exhaustion is a hypothesis, not a proven diagnosis. Production units remained fenced; this was a test-trigger failure, not demonstrated fence escape.

The test-only correction enables `FlushPending=yes` and `DeferAcceptSec=30s`: a client first records an actual completed TCP connection, then sends explicit QA bytes to trigger activation. Send/reset errors remain separate from connection success. Success still requires a fresh failed exact inhibit condition and inactive production units/MainPID0; no weaker acceptance or blind restart was added. This proves traffic-caused activation, not payload delivery/read. Failures now capture bounded socket status and journal diagnostics before cleanup, preserving cleanup exceptions without hiding the original failure. Production helper and installed units are unchanged. Final local devpy lane passed91.2s; focused socket coverage includes19 tests. Fresh hosted execution of this correction remains owed.

PR1427's exact-head iOS run47854688878 attempt3 **SUCCESS** at `a6a008c80eb0c3a4fb68102181f03ba9ddfdc032`, simulator job146884657144: actual build, unit and no-server fixture tests passed using the unchanged normal macos-26 workflow. Attempts1/2 remain infrastructure acquisition failures. No duplicate run or runner/source change was used. The PR remains open/unmerged; this closes the simulator-check obligation, not publication or trusted replacement admission. PR1423 remains draft and the task blocked. No merge/publication/deploy or production host/data access occurred.

### Corrected socket protocol: exact-head eight-case success

[Run47900857512](https://github.com/scottopell/phoenix-ide/actions/runs/47900857512) **SUCCESS** at exact controller `7b4329de18bc24f3c6e7ae85be500b5681adb7b9`, lifecycle job146919873859. The corrected probe ran in all eight guests. All8 reports equal their terminal evidence reports; QEMU exits0. Independent source-bound review checked all14 interrupted traffic boundaries:42 production connections refused,42 controlled trigger connections completed and sent successfully, each boundary with a fresh failed inhibit condition and stopped production units/MainPID0. Send-failure handling is unit-tested, not exercised by these successful guest connections.

All79 original inventory entries verified before/after unchanged retention of82 downloaded files in [receipts/lifecycle-7b4329de1](receipts/lifecycle-7b4329de1/README.md). Original inventory SHA256 `a566658b70c59d776e7ea4b68a8da7b2cf12df1c6cc93a9b9330c4d1c7f7f293`; original ZIP SHA256 matches GitHub artifact digest `739c0938d8ea2ce722d03d05149e9dae3848528b6d0f8203869f22604e7589ad`. Exact Git source hashes include new socket probe `7270f538139e424a6e4fa49458489a73c7f0f7b461341098dd5fba6de4a3f9ed`; helper and frozen TEST INPUT application identities are unchanged. Partial-prefix67/reboot/explicit fixture repair/retained CLI replay, exact198-entry target registry and own CLI claim cleanup were checked against reports and source-bound assertions. Original guest database/proof/binary objects and a separate post-CLI filesystem snapshot are not retained; this is not independent SQL re-query or production admission.

Exact7b4329 normal CI47902788065 attempt2 and macOS app47902788404 **SUCCESS**. CI attempt1 codegen did not execute: its archive download timed out after5minutes; retrying only failed jobs on unchanged source passed actual codegen. All four test shards passed. A transient GitHub502 interrupted the watcher, not the check. Redundant baseline build47902787805 was intentionally cancelled; no new application candidate was needed. These successes qualify7b4329, not any later documentation/evidence retention commit. Published compatible replacement verification/binding, controller orchestration and final host admission remain open. Task BLOCKED / PR1423 DRAFT / no shipment or production access.
