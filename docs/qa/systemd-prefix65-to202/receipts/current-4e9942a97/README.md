# Current-catalog / canonical-channel increment receipts

These are **TEST ONLY** private build and source-test receipts, not an official candidate or cutover approval. See [the scoped matrix](../../REQUALIFICATION.md).

## Source boundaries

- Main integrated: `52c373353800fc8df10f0f50d58f3169fcfd715c`.
- Substantive implementation: `4e9942a9759de831d0ce50fd7ecdf707acd0adcd`; audited baseline run48090163609, candidate artifact16183150495 and guest artifact16183186435.
- Task allocator collision-only fix: `65bd27f5bb7b18b2153166e3992101d678b06b5a`; ordinary CI48090736089 and macOS48090736025 both success. Rust artifacts identify actual PR merge checkout `d8d2da46ef10743c1e9c7e35f03230497a820485`, not direct-head builds.
- Automatic later private baseline48090735239 also passed on65bd. Its artifact inventory/status are retained, not substituted for the independently byte-audited4e994 ELF.

## Evidence map

`guest/` retains the original small guest artifact tree without edits, including its own14-file `receipts.sha256`, canonical report/frame, raw serial and exact-source manifests. `independent-audit.json` is the new independent reviewer e4d3cb68's structured report; it independently checked framing, strict re-export, all14 receipt hashes,26 Git source hashes, no-AVX flags, complete199-entry ledger, both migration invocations, fixtures/integrity/FKs. The reviewer did not download candidate ELF bytes or inspect DB bytes; the parent separately downloaded candidate ZIP, matched API SHA, and streamed both ELF entries through SHA256. `candidate-archive-byte-hashes.txt`, API artifacts snapshot and candidate manifest bind those bytes. Full archive remains privately under `.phoenix/qa-evidence/current-4e9942a97/`, not committed.

`ci-focused-audit.json` is reviewer823cc80f's artifact-level proof: artifact digests, checkout lines,4140 nextest PASS records, actual focused test names and exact per-test stdout. The requested predecessor executor names did not exist; they are explicitly not claimed as tested. Core/tools are excluded by hosted partition filters; their actual2+1 passes are in separate local logs. Private raw CI evidence ZIPs remain in `.phoenix/qa-evidence/current65bd-ci/`.

Local DB and broad checks ran precommit dirty source matching the substantive change. `local-rust-unqualified-filter-zero-tests.log` is a retained mistaken invocation with **zero tests**, not pass evidence; `local-rust-exact.log` is the actual named1-test pass. `main-catalog-authority-diff.txt` is intentionally empty: the inspected production qualification/tool/executor files equal integrated main. `failed-task-validation.log` preserves the failure before allocator repair. Previous source4e994 ordinary CI/macOS cancellations are retained, not green.

The inherited source review found extra identity/nonfinite-JSON admission weaknesses before commit; the implementation now has exact nested identity keys/types and strict finite JSON. This inherited review account is context, not independent new approval. The fresh independent artifact review found no defect in the resulting admitted receipt. No historical receipt was rewritten.

`SHA256SUMS` covers this directory excluding itself; the nested original receipt inventory remains untouched. Archive/source digests establish byte identity, not independent guest authenticity. Second comparison means ledger/integrity/fixture semantics, not all-table byte equality. No full lifecycle/startup/provider/latest-main official artifact/live-host proof is implied.
