# Current-main integration and private requalification increment

This increment follows the historical snapshot in [PREMERGE](PREMERGE.md). It keeps PR1423 draft and unmerged. It authorizes no publication, tag, version bump, release dispatch, new infrastructure/spend, Homelab access or live mutation. Results must name exact source/artifact; private builds are **TEST ONLY**, not official Linux candidates.

## Integration

Merged main `52c373353800fc8df10f0f50d58f3169fcfd715c` non-destructively in `41de8420e95ee5cf3d0c8981f44cab6f9662c6a7`. The only conflict was the ADR index: main ADR365 is preserved; the branch's colliding qualification ADR was renumbered367, with active references updated. No historical receipt was edited. The merge preserves main model/runtime production behavior and existing exact ledger guards; no rebase/force-push was needed.

## Changed inputs and narrowly scoped matrix

| Input / check | Evidence required in this increment | Boundary |
| --- | --- | --- |
| Supported model catalog | Opt-in `catalog: current-main` selects `claude-sonnet-5-5` consistently in deterministic discovery, inference request/SSE checks and exactly three synthetic seed model literals; omitted catalog stays RC39/Sonnet4.6. Focused Python tests plus actual-schema Rust regression. | Mock/route preparation, not real Anthropic or Sol inference. Observed discovery is checked if present; provider-log validation alone does not require discovery. |
| Genuine201 private current-catalog fixture | `private_current_catalog_runtime_fixture_migrates_201_to_202_and_preserves_data`: genuine schema201 seed/decode, complete ordered ledger202, one migration then zero, preserved conversation/messages and complete batch/run snapshots, integrity/FKs. | Source unit test, not a server journey or shipped artifact. Frozen SQL seed is unchanged. |
| Exact Sol6.2 parallel Work parent | Existing core `subagent_qualification` all-catalog/retired-ID tests, tool `schema_guidance_uses_exact_parent_qualification`, runtime qualified-parent/unqualified-parent/Explore authority regressions remain part of exact-head ordinary CI. | Deterministic native admission/schema tests, not provider orchestration. Main's catalog/capability implementations are unchanged by this increment. |
| Sol real-provider probe | Imported main's [LLM executive](../../../specs/llm/executive.md) records disposable DEBUG Responses-gateway parent `00282fbc-0a66-43a6-95d0-25dd37bae263`, one batch `9802fe0b-78e5-49ab-849f-aaad4ee1fb99`, two separate-file Work children with ~29.8s overlap. | Historical upstream probe evidence, **not** a fresh run here, not candidate-bound musl proof. No credentialed provider or spending in this increment. |
| Canonical semantic receipt | Non-TTY virtio `phoenix.qa` channel, bounded length/SHA256/base64 frame; strict complete JSON schema and exact nested build identity. Retain raw frame and canonical receipt separately. Regressions cover console shutdown interleaving, truncation, duplicates, corruption, nonfinite JSON/extra identity and semantic mismatch. | Digest detects corruption/completeness, not independent guest authenticity. Diagnostic console JSON is never canonical evidence. |
| New private musl bytes / no-AVX migration | Existing isolated baseline workflow builds exact clean source once; bind run/attempt, artifact ID/archive digest, source/build identity, ELF/debug/BuildID, full registry digest and ledger. Guest checks authentic synthetic65→202 migration/semantics/integrity/FKs and exact same candidate's second migration + repeated semantic equality. | Second comparison covers ledger/integrity/fixture semantics, **not** all-table or byte equality; no startup/lifecycle/provider/production data proof. |
| Ordinary CI and macOS | Exact qualification-head ordinary CI, plus explicit macOS job status (including capacity failure rather than assuming success). | A later evidence-only head is separate and must not inherit status. |
| Previously passing RC39 lifecycle/native refusal/restart/source replay | Preserve immutable receipts and scoped reported acceptance; do not rerun unchanged RC39 cases. | No transfer to newer executable; no reusable replay waiver or new candidate qualification. |

## Private fixture preparation is not a private runtime admission route

For an offline private plan, copy the original plan and add `"catalog": "current-main"`, then use `runtime_guest.py private-seed --plan PRIVATE_PLAN.json --output PRIVATE_SEED.sql`. This writes a new exclusive mode0600 seed from the digest-verified frozen source; it does not open a database or run an executable. The published frozen201 exporter explicitly rejects this catalog. The existing published journey still admits only official RC39 bytes. These guards deliberately prevent accidental reinterpretation of old receipts.

## Remaining candidate boundary

The existing private baseline route is independently useful before publication and is being used for changed inputs. It is not an official release or a protected runtime route. Before an **official latest-main Linux candidate** can be qualified, its owner must provide an exact official source/asset/checksum/BuildID/registry binding through the normal release process (outside this increment). No eligible newer official artifact was established at the prior fresh observation; verify anew rather than infer binary equivalence.

An official artifact alone is not a green gate: newer bytes require candidate-bound runtime/lifecycle and updated-model journey evidence, with real-provider proof kept separate from deterministic mocks, plus owner-controlled actual-host restored-copy/protected-service acceptance. Current protected helper has no same-host non-disruptive alternate-path dry-run. See PREMERGE's checklist. Shipped-binary same-origin admission replay remains unproved; RC39's reported source/binary evidence combination acceptance is not transferred.

## Results

Exact run/artifact/local check results and independent review records will be retained with the source-bound receipt directory after the qualification-head run. No pending check is green merely because its implementation or prior candidate passed.
