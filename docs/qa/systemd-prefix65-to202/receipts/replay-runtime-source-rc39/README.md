# Exact RC39 supplemental internal-runtime replay regression

**Bounded source-level PASS; shipped-binary replay gate and host gate unchanged.**

Commission: exercise the native internal replay handler using exact published RC39 source plus test code only. No release/server/route modification, deployment, merge, Homelab access or new hosted qualification run occurred. This is not evidence substitution approval.

## Source and separate test delta

- Pristine published commit `259791e33667eccdebf741d3d3f7ffdf54b77a09`, tree `b91c6948afa6eb6fd546979e94c88ae625c63e0d`, retained as `pristine-source-259791e33.tar.gz` (`git archive --format=tar COMMIT | gzip -n`) and exact `git ls-tree -r --full-tree COMMIT` in `pristine-tree.txt`. Independent audit compared all 4,388 regular archive members and 15 symlink targets with exact Git blobs, with no missing/extra leaves. Archive is unmodified source, not an executable attestation.
- `test-only.patch` is a separate supplemental delta to exactly two files: `runtime.rs` and `runtime/native_spawn.rs`. Test body/helper are inside the existing cfg(test) module; counters/accessors at runtime sites are individually cfg(test). No non-test production behavior, dependency, Cargo.lock, route or release bytes change. Patch SHA256 `9a529be3c5e43c6220b88fc912cfb3e07ce214195e22e69b5476d1a3e25d7b9a`; applying it to the pristine tree yields supplemental test tree `3f13e361e9735f19464e5bf04049dde88b7d0898` (not a release commit).
- `identity.txt` records source/test tree, compiler, platform and capacity. A detached local source worktree under the approved scope was used, sharing the existing target cache. It was never a Phoenix server or VM. One Cargo build job and one Rust test thread were used; fresh free space remained over 60GB. Build output is not relied on as retained evidence.

## Native test and assertions

`runtime::scope_liveness_tests::native_continuation_handler_replays_successor_origin_without_effects` calls **RuntimeManager::handle_continue_request**, the exact RC39 owner of this native handler (the earlier proposal called it ConversationRuntime).

It creates a real persisted successor, original accepted budget-exhausted child, and successor assistant ToolUse with matching persisted ToolExecuting origin. First continuation admission uses native runtime admission, not a fabricated receipt, and deliberately does not activate the child. With parent transcript/assistant-message/tool-use identity and input unchanged, a fresh proposed batch token returns Continued with the same admitted run, Explore mode and replayed=true. Both nonterminal and persisted BudgetExhausted outcome projection are checked. Changing additional_turns at the same origin returns the specific changed-argument rejection in both states.

Every replay/refusal compares all persisted table row values before/after, checks no native write-issue attempt, no activation attempt or canonical child-run kick, empty runtime registry and closed controls. Permission is pre-released, so a wrongly attempted activation is not hidden by withholding it. This establishes observed no-new-run/instruction/dispatch effects, not an external running-child journey.

## Raw execution and corrections

Run from the exact-source worktree using existing local Cargo resources:

```sh
CARGO_TARGET_DIR="$PARENT/target" CARGO_BUILD_JOBS=1 RUST_TEST_THREADS=1 \
  cargo test --locked -p phoenix_ide \
  runtime::scope_liveness_tests::native_continuation_handler_replays_successor_origin_without_effects \
  --lib -- --exact --nocapture
```

`native-runtime-test-attempt4.log` records **1 passed, 0 failed, 2755 filtered; EXIT_STATUS=0**. The named test actually ran; this is not a zero-test pass or full-suite claim. `fmt-check.log` records `cargo fmt --all -- --check` exit0. `git diff --check` also passed.

All unsuccessful attempts survive:

1. Attempt1 selected nonexistent package `phoenix-ide` rather than `phoenix_ide`; no test compiled/executed.
2. Attempt2 reached compilation and failed the SQLx dynamic query-safety gate in the test's all-table snapshot helper. `test-only-attempt2.patch` preserves it; the correction uses explicit AssertSqlSafe around escaped identifiers read from SQLite schema, only inside test code.
3. Attempt3 compiled and executed but failed the test's expected terminal report None. Exact RC39 correctly returned the fixture's nonempty failure text. `test-only-attempt3.patch` and raw log survive. The final expectation is the independent literal Some("fixture turn budget exhausted"), matching terminal_sub_agent_outcome. Neither product code nor the replay contract changed. The reviewer explicitly corrected its earlier missed assertion mistake.
4. Attempt4 passes with the final retained patch. Existing ts-rs serde-attribute warnings are retained, not suppressed.

`independent-review.md` records static review, the missed assertion/correction and independent reading of the passing raw output. `independent-source-audit.json` records the prior patch hash/pending attempt3 observation; final hash/result transition is appended explicitly in the review rather than rewriting that audit.

## Exact-head ordinary CI snapshot

`current-head-ci-run.json` and `current-head-ci-jobs.json` snapshot [48026336449](https://github.com/scottopell/phoenix-ide/actions/runs/48026336449), exact pre-supplement head `c1cab391cffb4512e502cb9d9fb5a70a0f5c994d`, still **in progress**. Source/plan, prefix65 migration, both release-helper platforms, clippy, dev.py, UI/specs, E2E, tasks, geometry and musl jobs completed successfully. Rust build/qualification/upload job remains running; no completed Rust test-shard pass is claimed. Typed-codegen/witness and helper report are skipped. No retry was dispatched. This is separate from the successful local one-test result; later evidence-head CI is reported in the PR, not assumed green.

## Proof boundary

This is exact-source **internal handler** replay coverage, not unmodified shipped-executable external admission replay, full parent settlement, actual child activation/execution, restart or full-suite success. Terminal state is established through the DB API. Only changed turn budget and one terminal outcome are exercised. Sequential row snapshots prove observed committed values, not absence of transient reverted writes, physical WAL/schema identity, external effects or concurrent-writer safety; SQLite quote's general embedded-NUL limitations are not encountered here. Counters observe canonical activation/kick entries and are complemented by native source inspection.

The original published binary, full qualification NO-GO, draft/unmerged PR and separate host-admission gate remain unchanged. The commissioning coordinator owns any decision to accept source-level evidence in place of a different gate; no substitution was made here.

`RETENTION-SHA256SUMS` inventories this bundle excluding itself. Reproduction: inspect pristine archive safely, apply the final patch to an exact commit checkout, and run the named command. Do not apply failure-attempt patches cumulatively.
