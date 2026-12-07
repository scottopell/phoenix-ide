# Test-only lifecycle run c7293e3f2 — failed overall

Source: [Actions run 47886673295](https://github.com/scottopell/phoenix-ide/actions/runs/47886673295), controller `c7293e3f2728f73b4c3404339d6dfc61027642da`. GitHub reports both the workflow and its lifecycle job as **failure**. The application is the frozen CI-only candidate `2da55e5c055614903922e43ead6c277839c1de60`, artifact run `47840947541`, not published rc38 bytes. These are synthetic disposable KVM guests; no production admission, merge, deployment, or publication is established by this receipt.

## Failure and interpretation

The host log ends with `AssertionError: actual candidate migration68 failure missing`. The exact controller's `kvm_lifecycle_probe.sh` checks for the shorthand `migration68 malformed PR review` in the migration command's stderr. The guest instead reports the actual diagnostic:

```text
Error: Serialization("migration 68 cannot decode pending commission review state for conversation fixture-review-pending-zz-malformed-65: invalid type: integer `7`, expected a string")
```

The candidate command was `/opt/phoenix-ide/phoenix-ide --migrate-only` and returned 1. The full expected diagnostic recorded by the fixture is present; the host's shorthand is not. This is a wrong expected-diagnostic assertion, not evidence that the candidate migration failure was absent.

`migration68-repair-replay/serial-normalized.log` contains a terminal `PHOENIX_LIFECYCLE_REPORT` with `phase: passed` and `result: committed`. **A passed guest terminal report is not a passed workflow.** The host assertion prevented the standalone `migration68-repair-replay/report.json` from being written. That file is intentionally absent: no replacement report has been synthesized and no raw evidence has been edited. The guest's subsequent semantic assertions in the host validator cannot be claimed as executed after the failing assertion; the independent static checks below are separate review evidence.

## Independent review

- Verified all 78 entries of the original `receipts.sha256` before copying and after copying. Compared the complete 79-file raw tree, including the inventory itself, byte-for-byte by SHA256; the source tree remained unchanged. Inventory SHA256: `7c64d3897815d247e90a640839476c58a882f0bbc38ed194b3648e8a54d2b139`.
- Compared helper source SHA256 `72d97880309b985fcf425d654077d8e92889780753e4ab4d214badfe9b36dcc7`, harness SHA256 `39f3c015eb1db826c29debbcc05a65e160a33226d8032ac942689d2448be2da7`, and all four fixture/rehearsal source hashes against Git objects at the exact controller commit, not the mutable working tree. All matched.
- Verified all 26 source-file hashes in the candidate build manifest against its exact application commit. Candidate identity and binary hash agree with the test-only binding: `8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`. The payload inventory records that same candidate hash and the helper/harness hashes. The retained helper is a materialized **TEST ONLY** copy (SHA256 `ddec2bd10c53470b3a4eac3feb841aa6f32e9a8b9af001eaeb13497c75237bda`) with two published-target constants rebound; it must not be mistaken for unmodified production helper bytes.
- The migration-failure checkpoint ledger is exactly versions 1–67. Explicit labeled fixture repair deletes malformed conversation `fixture-review-pending-zz-malformed-65` and scope `fixture-review-pending-scope-zz-65`; its pre-replay ledger equals that checkpoint ledger. This is a fixture-data repair, not automatic repair of user data.
- An actual reboot is recorded: `a1dfeeaf-32f9-4eae-83d2-636c20b47cfa` → `4e4c0b6e-f0e0-4442-9a7f-ad1766d6981f`. Service/socket manual starts are refused both at checkpoint and after reboot. Both traffic receipts show inactive units/MainPID 0, refused TCP connections to the stopped application listener, and accepted traffic on a separate controlled test socket causing a fresh failed condition evaluation. The stopped application listener's connection refusals alone are **not** activation attempts.
- Fresh-process retained-helper `recover-current --manifest …` returns 0 and `committed`. Terminal status is committed, with active service/socket and positive MainPID. The terminal semantic ledger exactly matches all 198 version/name pairs in the candidate binding through version 201, with intentional gaps 99, 154, and 157. The guest reports SQLite integrity `ok`, no foreign-key violations, and ordinary, historical, and Close fixture rows `verified`.

These are consistency checks of retained reports and source bindings, not a new guest execution or independent SQL inspection of the guest database. Build/payload/image hash records are retained; binary, ISO, and database bytes themselves are not present here and were not rehashed during this review.

## Raw inventory and additions

The entire supplied `/tmp/lifecycle-c729/lifecycle-evidence` tree is retained unchanged, including all eight case directories, original serial streams, normalized streams, evidence logs, manifests, hashes, and seven host-exported case reports. The other seven reports record their expected outcomes: cutover/postmarker/CLI recovery committed, three postmarker fault cases current-forward-failed, and premarker rolled back. Those reports do not override the failed overall workflow.

`lifecycle-host-evidence.json` and `candidate-artifact-list.json` are unchanged supplemental raw files supplied alongside the tree; their hashes are recorded in `independent-review.json`. The host evidence's own `result: passed` concerns its migration-only rehearsal, not the lifecycle workflow. This README and `independent-review.json` are review additions and are deliberately outside the original inventory. `receipts.sha256` has not been regenerated or expanded.

To recheck the original inventory from this directory:

```sh
shasum -a 256 -c receipts.sha256
```
