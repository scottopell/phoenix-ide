# Final-head lifecycle 550f4a833 — FAILED hosted run

[Actions run 47897561134](https://github.com/scottopell/phoenix-ide/actions/runs/47897561134) **FAILED** at controller `550f4a83348bbffa9d7fe31d6e8514f9b8212c81`. The eight-guest lifecycle step failed; successful receipt upload is not successful qualification. Seven exported case reports have `phase=passed`, but **seven case passes are not a workflow pass**. The ordinary `postmarker` case failed its post-reboot temporary-listener probe **before recovery** and has no exported `report.json`. No missing report has been synthesized.

These are disposable hosted KVM guests with synthetic historical65 fixtures, no guest network or shared filesystem, and **no production admission**. The frozen candidate source is `2da55e5c055614903922e43ead6c277839c1de60`, built in [run 47840947541](https://github.com/scottopell/phoenix-ide/actions/runs/47840947541), not the controller source. Candidate binary SHA256 is `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`; this is not the published rc38 binary. `hosted-run-metadata.json` is a supplemental GitHub API capture of run/step conclusions.

## Actual case outcomes

Results below are read from the retained raw reports, not inferred from QEMU shutdown or workflow upload status. In particular, the first two listed cases, cutover and postmarker CLI recovery, both succeeded individually.

| Case | Probe outcome | Actual transaction result / evidence |
|---|---|---|
| `cutover` | PASS | `committed`; same boot; candidate health, complete 198-entry ledger through 201, integrity `ok`, FK `[]`, selected historical/ordinary/Close semantics |
| `postmarker-cli-recovery` | PASS | `committed`; reboot; materialized test-only retained helper `recover-current` subprocess returned 0 with `committed`; target semantics verified |
| `migration68-repair-replay` | PASS | `committed`; partial migration failure, reboot, explicit fixture repair and retained-helper CLI replay; target semantics verified |
| `postmarker-helper-tamper` | PASS (expected refusal) | `current_forward_failed`; recovery refusal, not successful finalization |
| `postmarker-config-tamper` | PASS (expected refusal) | `current_forward_failed`; recovery refusal, not successful finalization |
| `postmarker-lsof-unavailable` | PASS (expected refusal) | `current_forward_failed`; recovery refusal, not successful finalization |
| `premarker` | PASS | `activation_failed_rolled_back`; reboot, unchanged stopped source, predecessor recovery |
| `postmarker` | **FAILED before recovery** | `SocketProbeError('temporary activation listener did not accept any TCP connection')`; raw failed state and traceback only; no final transaction result/report |

All eight `qemu-exit.txt` files contain `0`. That describes emulator exit, not guest test success: the failed guest's lifecycle service exited with status 1. CLI cases exercise a materialized TEST ONLY helper copy, not production release admission or complete deployment CLI orchestration. Nested `source_kind=published_release` status fields retain the helper's encoding; the top-level test-only provenance is authoritative about this synthetic input.

## Failed postmarker evidence and interpretation

See `postmarker/evidence.log` and the unchanged serial logs. Initial/checkpoint boot was `5a64ddc2-fbc6-4bfa-ac5f-8aa866896902`; reboot/failure boot was `16d081b9-31ea-404a-be4f-45c2698d5e65`. The checkpoint ledger reached 201. Checkpoint controlled traffic recorded one accepted temporary-socket connection and two refused attempts, a fresh failed inhibit condition, inactive service/socket and MainPID 0. Production-port checkpoint attempts were refused and are explicitly not activation attempts.

After reboot, both manual start attempts were refused. `resume_recovery` failed while evaluating `state['reboot_traffic'] = traffic.assert_fenced_traffic(...)`; its temporary dependency-trigger listener failed the requirement that any TCP attempt connect. Thus `reboot_traffic` was not persisted and recovery/finalization was not reached. The raw failure state does not establish successful ordinary postmarker recovery on this controller.

The journal contains **twenty rapid service condition skips** at the checkpoint (19:06:52.273–.280), and another twenty paired service/socket skips during the reboot probe (19:07:07.964–.971), compared with only three connection attempts per probe. This is consistent with a queued-connection/retrigger storm rather than a one-to-one attempt/activation relationship. However, the failed reboot probe did **not** export its temporary socket's `Result`, per-attempt outcomes/errno, or equivalent decisive diagnostics. The `Result: exit-code` shown in the logs belongs to the lifecycle runner, not the temporary socket. **A trigger-limit result is not confirmed.** Nor does failure of the temporary test listener establish a production fence failure: the retained production service/socket status is inactive with failed conditions. Preserve the failure and uncertainty rather than promote a plausible mechanism to a demonstrated cause.

## Raw retention and verification

All **81 files** supplied under `/tmp/lifecycle-550` were copied byte-for-byte. The contents of its `lifecycle-evidence/` directory are at this receipt root, preserving internal relative paths. The two supplemental source-root files, `candidate-artifact-list.json` and `lifecycle-host-evidence.json`, are also retained unchanged here. The host evidence's `result=passed` is explicitly migration-only (published rc38 native rehearsal); it is not a passing systemd lifecycle result.

- `receipts.sha256` is the **unchanged original workflow inventory**, containing 78 entries. It does not inventory itself or the two supplemental source-root files.
- `retention-before.sha256` records hashes of all 81 supplied raw files before copying; `retention-after.sha256` records their destination hashes after copying. The inventories match exactly, including the original inventory and both supplemental files; the source was rechecked unchanged after copying.
- Every original workflow inventory entry was independently checksum-verified. Absence of `postmarker/report.json` is preserved, not repaired.
- This README, the two retention inventories, and the supplemental GitHub run metadata are explanatory/retention additions, not original workflow output; they are not added to or substituted for the original inventory.

From this directory, verify raw retention with `shasum -a 256 -c retention-before.sha256`, `shasum -a 256 -c retention-after.sha256`, `cmp retention-before.sha256 retention-after.sha256`, and `shasum -a 256 -c receipts.sha256`.
