# Current-main integration and private requalification increment

This increment follows the historical snapshot in [PREMERGE](PREMERGE.md). It keeps PR1423 draft and unmerged. It authorizes no publication, tag, version bump, release dispatch, new infrastructure/spend, Homelab access or live mutation. Results must name exact source/artifact; private builds are **TEST ONLY**, not official Linux candidates.

## Integration

Merged main `52c373353800fc8df10f0f50d58f3169fcfd715c` non-destructively in `41de8420e95ee5cf3d0c8981f44cab6f9662c6a7`. The only conflict was the ADR index: main ADR365 is preserved; the branch's colliding qualification ADR was renumbered367, with active references updated. No historical receipt was edited. The merge preserves main model/runtime production behavior and existing exact ledger guards; no rebase/force-push was needed.

## Changed inputs and narrowly scoped matrix

| Input / check | Evidence required in this increment | Boundary |
| --- | --- | --- |
| Supported model catalog | Opt-in `catalog: current-main` selects `claude-sonnet-5-5` consistently in deterministic discovery, inference request/SSE checks and exactly three synthetic seed model literals; omitted catalog stays RC39/Sonnet4.6. Focused Python tests plus actual-schema Rust regression. | Mock/route preparation, not real Anthropic or Sol inference. Observed discovery is checked if present; provider-log validation alone does not require discovery. |
| Genuine201 private current-catalog fixture | `private_current_catalog_runtime_fixture_migrates_201_to_202_and_preserves_data`: genuine schema201 seed/decode, complete ordered ledger202, one migration then zero, preserved conversation/messages and complete batch/run snapshots, integrity/FKs. | Source unit test, not a server journey or shipped artifact. Frozen SQL seed is unchanged. |
| Exact Sol6.2 parallel Work parent | Existing core `subagent_qualification` all-catalog/retired-ID tests, tool `schema_guidance_uses_exact_parent_qualification`, runtime `work_subagent_cwd_guard_tests` qualified-parent/unqualified-parent/Explore authority regressions are inspected in ordinary CI for the updated PR head. | Deterministic native admission/schema tests, not provider orchestration. Main's catalog/capability implementations are unchanged by this increment. |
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

### Private source `4e9942a97` — PASS within migrate-only scope

[Run48090163609](https://github.com/scottopell/phoenix-ide/actions/runs/48090163609), job147561320553, completed successfully. Guest artifact16183186435 is 71,851 bytes, archive SHA256 `aa01900937d0a05279834996faa15b637446d1cf607f8903fd9dbebe75158645`. Candidate artifact16183150495 is 56,382,868 bytes, archive SHA256 `a67166461b353c0dc9269af09abead77e9b66def4c664634148e157662f83d14`. The parent independently downloaded the candidate ZIP, matched the API digest, and streamed both ELF entries through SHA256 without executing them:

- Candidate ELF: 51,317,784 bytes; SHA256 `8e6b87f4ce9463a23d42655cb2d0e5d368bc59f0d8091158a90981a71ac7899f`.
- Debug ELF: 38,211,352 bytes; SHA256 `d751405d1ccba23a345342a020ec03f6fc580c20a980939a452d6a9e30cf91de`.
- Manifest BuildID: `5edfebea3b9a40f775e221847b9d734c851cfd63`; identity version `0.13.2-rc.39`, full source `4e9942a9759de831d0ce50fd7ecdf707acd0adcd`. The version string does **not** make this private ELF the official RC39 asset.

Independent artifact review verified all14 receipt hashes, all26 build-source hashes against exact Git blobs, strict dedicated-frame decoding and exact canonical re-export, and the complete199-entry `(version,name)` ledger through202. SSE2 is present; AVX/AVX2/BMI1/BMI2 are absent. Both candidate migration exits are0, integrity is `ok`, foreign-key violations are empty, fixture checks pass, and second-invocation semantics are unchanged. `qualification_pass=false` remains correct: no startup, protected lifecycle, provider or production proof. Raw channel, serial, metadata, canonical report, API snapshots and audit are retained in [receipts/current-4e9942a97](receipts/current-4e9942a97/). Full candidate ZIP is retained privately, not committed.

### Local source checks

- `./dev.py check --lanes devpy,spec-shape,cargo-fmt`: all3 lanes passed. This was a precommit dirty-source run matching the substantive4e994 change, not a clean hosted candidate run.
- Exact fully qualified DB regression: **1 passed**,0 failed,1499 filtered. The earlier unqualified `--exact` invocation ran **zero tests** and is retained explicitly as non-evidence.
- Core exact-parent qualification: **2 passed**,0 failed,436 filtered.
- Tool `subagent::tests::schema_guidance_uses_exact_parent_qualification`: **1 passed**,0 failed,697 filtered on source65bd.
- Integration initially exposed duplicate task ID99014. Allocator-produced rename to93010 preserved the body byte-for-byte; local validation passed1268 task files. The old CI failure/cancellation is not reported green.

### Exact-head CI

Source65bd27f5bb7b18b2153166e3992101d678b06b5a contains only the allocator task rename beyond4e994. Its macOS app run48090736025 **passed**, including `build-and-test`. Ordinary CI48090736089 **passed** on attempt1, including all4 Rust test shards, codegen, clippy, E2E, geometry, UI/specs, devpy, task validation, published-prefix migration and both platform release-helper checks. It reports head65bd, but Rust checks actually checked out GitHub's PR merge commit `d8d2da46ef10743c1e9c7e35f03230497a820485` (65bd into52c); this is PR integration evidence, not a direct-head binary build. The early-source and private-baseline jobs have their own explicit source checks. Prior source4e994 CI48090163622 and macOS48090163756 were cancelled after the new push; the task-validation failure preceded cancellation. Later source65bd private baseline48090735239 also **passed** automatically; its API status/artifact inventory are retained, but its distinct ELF is not claimed independently byte-audited here. The4e994 artifact remains the independently audited changed-input baseline. No manual dispatch or unchanged-case rerun was requested.

The four small Rust evidence artifacts independently show4140 passing nextest records across partitions. The new DB regression passed in that merge tree. Actual runtime pass names include `runtime::executor::work_subagent_cwd_guard_tests::{qualified_parent_model_admits_multiple_luna_work_children,luna_parent_still_rejects_multiple_work_children,unqualified_builtin_parent_models_remain_sequential}`; the Explore restriction also has a hosted PASS line. Earlier handoff names `qualified_parent_can_admit_overlapping_work_children` and `unqualified_parent_cannot_admit_second_overlapping_work_child` do not exist at this source and are **not** execution evidence. The hosted partition filter excludes core/tools; the2 core and1 tool passes above are separate local evidence. See `ci-focused-audit.json` for raw named lines, per-test output, filter exclusions and checkout provenance. No overlap/provider orchestration is inferred from these admission tests.

Final evidence-only commits must not inherit65bd's green checks. The source/artifact statuses above remain bound to their actual SHAs; final-head check discovery is reported separately in the PR.

### Fresh official boundary snapshot

At the post-build API observation, main remains `52c373353800fc8df10f0f50d58f3169fcfd715c`. The newest release listing, including prereleases, remains official `v0.13.2-rc.39` on `259791e33667eccdebf741d3d3f7ffdf54b77a09`; no official exact-latest-main Linux asset was established. This is the smallest remaining official-candidate input blocker, not permission to publish. The ordinary stable-only `releases/latest` view is insufficient for this check; the retained release-list snapshot includes prereleases.
