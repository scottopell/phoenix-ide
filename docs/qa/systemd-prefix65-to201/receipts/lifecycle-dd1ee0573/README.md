# Test-only lifecycle run dd1ee0573 — hosted eight-case success

[Actions run 47892855348](https://github.com/scottopell/phoenix-ide/actions/runs/47892855348) reports **success** at exact controller `dd1ee05730a5cc07957af7fe8cc5528b2de2145e`. The guest/application remains the frozen **TEST ONLY** candidate `2da55e5c055614903922e43ead6c277839c1de60` from artifact run `47840947541`, not published rc38 bytes. This receipt records synthetic disposable KVM guests, source/evidence review, and a separate local parser replay. It is not production admission, a production upgrade, merge, publication, or a new hosted run of the local parser revision.

## Retention and source binding

The complete supplied `/tmp/lifecycle-dd1ee/lifecycle-evidence` tree is retained unchanged: all eight case directories, eight host reports, original/normalized serial logs, manifests, hashes, transport metadata, evidence logs, and original inventory. All **79/79 inventory entries** verified before and after copying; all **80/80 raw files**, including the inventory, match their source SHA256 after review. The source tree was not modified. Original `receipts.sha256` was neither regenerated nor expanded.

Unchanged supplemental `lifecycle-host-evidence.json` and `candidate-artifact-list.json` are retained alongside the tree. The README and `independent-review.json` are review additions outside the original inventory. The host evidence's separate rehearsal `result: passed` is not the authority for the lifecycle workflow conclusion; the exact GitHub run is.

Exact SHA256 values:

| Item | SHA256 |
| --- | --- |
| Original inventory | `32906ea04568009c32969efa84043b4544dd41fd451d3dac96accaadee2d6b0e` |
| Candidate binary, as recorded in manifest/binding/payload inventories | `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704` |
| Helper source at dd1ee | `72d97880309b985fcf425d654077d8e92889780753e4ab4d214badfe9b36dcc7` |
| Guest lifecycle harness at dd1ee | `39f3c015eb1db826c29debbcc05a65e160a33226d8032ac942689d2448be2da7` |
| Reconstructed TEST ONLY retained helper | `ddec2bd10c53470b3a4eac3feb841aa6f32e9a8b9af001eaeb13497c75237bda` |
| Hosted dd1ee shell/controller | `29f4d0731cd2a8817a72d9055a43b28429396b2e7924dd60cfb59971fd74b4b6` |
| Local follow-up shell/controller | `0105bc2078559c14045e21b16ab1676d853eb3094337d0c987b2629e9b368f3a` |
| Hosted inline report parser | `e9737b0b388433daaa3349d5e2ff1939a6dd8bfdecc4c45488bfca0a93c4348a` |
| Local follow-up inline report parser | `b726be40966121d0d44d33f228f1eb7c76fbe01c94843bb4210a3af53d37c0e0` |
| Supplemental host evidence | `3232c4237601e260bac1a8e7f8ec643ac3a85fb1790ef6cf036b06a6b1c5569a` |
| Supplemental artifact listing | `4bc9ad7815bf8ef2f3683c9f32cc69793b9ce925aec7cb0d27b11b733048b5fa` |

Independent checks used Git objects at the exact dd1ee controller and exact candidate commits, not mutable working-tree guest sources. All 26 candidate-manifest source-file hashes match. Per-case payload inventories bind helper, lifecycle harness, socket probe, semantic validator, and three fixtures to those exact sources. The test-input manifest binds all four fixture/rehearsal source hashes. The retained TEST ONLY helper hash was reproduced by changing exactly its two published-target constants to the frozen candidate commit/hash; it is not unmodified production helper bytes. `independent-review.json` records all checked source hashes.

## Eight reports and independent semantic checks

Each standalone `report.json` equals the single terminal `PHOENIX_LIFECYCLE_REPORT` in its normalized serial log, with `phase: passed`; all eight QEMU exit receipts are 0.

| Case | Expected terminal result | Independent review |
| --- | --- | --- |
| cutover | committed | No reboot; final active/enabled units, positive MainPID, exact target ledger and fixture semantics |
| premarker | activation_failed_rolled_back | Actual reboot; exact prefix65 checkpoint, unchanged offline source, predecessor terminal state |
| postmarker | committed | Actual reboot; final exact target ledger and fixture semantics |
| postmarker-cli-recovery | committed | Actual reboot; fresh-process retained-helper CLI returns 0/committed, reconstructed helper hash matches |
| migration68-repair-replay | committed | Actual partial migration failure at68, prefix1–67, explicit fixture repair, actual reboot and retained-helper CLI replay to target |
| postmarker-helper-tamper | current_forward_failed | Actual reboot; expected refusal; retained claim/inhibits; unchanged baseline database/ledger/proofs/candidate/deployed SHA; no migration rerun |
| postmarker-config-tamper | current_forward_failed | Same refusal-preservation checks for tampered configuration |
| postmarker-lsof-unavailable | current_forward_failed | Same refusal-preservation checks for unavailable writer probe |

All four committed reports have **all 198 version/name pairs exactly equal** to the candidate binding through version201, including intentional gaps99,154,157. Those 198 names were also extracted directly from the exact candidate's concrete `MIGRATIONS` registry and matched to the binding (registry source SHA256 `2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0`); prefix65 and prefix67 checkpoint names match the corresponding exact registry slices. Their reported SQLite integrity is `ok`, foreign-key checks are empty, and ordinary/historical/Close fixture rows are `verified`. Fault-refusal ledgers also exactly equal that target binding and remain unchanged from their baselines. The premarker report instead verifies the unchanged prefix65 source; it is not a target201 success.

For migration68, `/opt/phoenix-ide/phoenix-ide --migrate-only` returns1 with the full recorded `migration 68 cannot decode pending commission review state` diagnostic for malformed conversation `fixture-review-pending-zz-malformed-65` (`integer 7`, expected string). Its checkpoint ledger contains exactly1–67; explicit labeled repair deletes the malformed synthetic conversation/scope while preserving that ledger before replay. The retained helper then runs in a fresh CLI process, returns0/`committed`, and reaches the exact target ledger. This is deliberate fixture-data repair, not automatic repair of arbitrary user data.

All seven interrupted cases have distinct initial/final boot UUIDs, with initial=checkpoint and final=recovery. At **both** checkpoint and reboot, manual unit starts are refused; the application units remain inactive/MainPID0. Every application-listener TCP attempt is refused. Separately, traffic is accepted on a controlled test socket that requests the fenced service dependency; each receipt has `condition_result: no`, `ConditionPathExists=!/`, and a strictly increasing condition-evaluation monotonic timestamp. These are **14 fresh failed condition evaluations**, including the six boundaries from the three fault cases. Application-listener refusals alone would not establish dependency activation. Exact boot UUIDs and before/after timestamps are recorded per case in `independent-review.json`.

### Claims: cleanup versus intentional retention

The exact dd1ee `finish()` implementation requires the active claim path to be absent before emitting each of the five normal terminal reports. Non-CLI normal cases release the exact claim if still present; CLI cases first require that the retained CLI itself already released it. Reports do **not** contain an explicit cleanup boolean, so this is source-enforced evidence from successful report emission, not an independent filesystem inspection. The three expected-refusal cases take a different path: their explicit `recovery_refusal.claim` equals the nonempty baseline claim and their inhibits remain unchanged. Claim retention there is intentional and must not be described as cleanup.

## Hosted parser versus local parser-only follow-up

The hosted dd1ee parser checked fault-refusal invariants, but its indentation placed traffic assertions inside the non-fault branch. Therefore the hosted success must not be described as having executed those traffic assertions for the three fault cases. Their guest traffic receipts were nevertheless collected by the exact hosted guest harness.

The local follow-up shell differs from exact dd1ee **only** by dedenting that traffic-validation block so it runs for every interrupted case. This byte-level transformation was checked. The corrected inline parser was extracted and executed with its real arguments against **temporary copies** of all eight normalized logs; **8/8 passed** and every generated temporary report equals the original raw report. Original logs/reports/inventory were not rewritten. The guest/helper sources did not change for this parser correction. This is local validation of retained hosted evidence, **not** hosted execution at a new revision. Parser hashes above identify the exact newline-terminated extracted Python bodies used for comparison/replay.

## Limits and recheck

This review checks report consistency, exact-source bindings, reported semantic results, and local parser behavior. It does not independently query guest databases, rerun VMs, or rehash absent binary/ISO/database payload bytes. Payload/image digest records are retained, but those referenced artifacts themselves are not in this receipt. Synthetic fixtures, injected faults, and a TEST ONLY rebound helper do not establish production upgrade safety or readiness.

From this directory, recheck the unchanged original inventory with:

```sh
shasum -a 256 -c receipts.sha256
```
