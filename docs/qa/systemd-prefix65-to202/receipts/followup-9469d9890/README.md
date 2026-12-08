# First runtime-only follow-up: evidence-export failure

- Controller: `9469d989029d4083be5f8c27911d0ee2bae259f4`.
- Hosted run: [48019664609](https://github.com/scottopell/phoenix-ide/actions/runs/48019664609).
- Artifact: `16148023929`; API metadata and independently verified ZIP digest/size are retained here.
- Result: **failed, no runtime component pass established**. This is a harness failure, not an external runner gate.

The guest reached the direct runtime runner. Its nonzero return triggered the inherited bootstrap `ERR` trap (`PHOENIX_EXPORT_FAILURE=bootstrap` in the original serial log), which powered the guest off before the asynchronous exporter emitted its report/archive. The original evidence therefore cannot identify the individual case failures. Do not infer any passing or product-failing case from this attempt.

The corrected controller wraps the runtime invocation in an explicit conditional so a failed test can leave its report for the exporter, without changing the runner's assertions or the host's failed verdict. A shell regression executes that failure path with `set -Eeuo pipefail` and verifies that the exporter remains reachable.

All 14 entries in the original `runtime-evidence/receipts.sha256` were independently checked; see `original-checksum-verification.json`. Original serial, payload checksums, rendered transport and host job logs are retained unedited. `RETENTION-SHA256SUMS` inventories the retained files separately from the original inventory.

The workflow initially archived the entire controller repository. That original 119 MiB compressed archive is protected server-local evidence under `.phoenix/qa-evidence/`, **not build output**; its absolute server-local path, digest and size are in `controller-source-local-receipt.json`. It has not been deleted. Every regular archive member was independently compared byte-for-byte with `git show` at the exact controller; `controller-source-file-verification.json` records those hashes. GitHub also retains the original archive in the linked artifact for its configured retention period. The corrected workflow archives only relevant versioned controller source, avoiding recursive duplication of earlier receipt bundles.

The prior eight-case lifecycle/runtime component pass remains separate: run `48009354116`. This failed follow-up does not replace or invalidate its retained receipts. Full qualification remains **NO-GO**.

A separate retention audit rechecked the original downloaded ZIP digest/size, compared every retained runtime file with that ZIP, rechecked the protected local source archive's digest/size, and compared all 5,613 regular source members against the exact controller's Git blobs. See `independent-retention-audit.json`. The original failure narrative above is unchanged: this attempt did not export per-case results.
