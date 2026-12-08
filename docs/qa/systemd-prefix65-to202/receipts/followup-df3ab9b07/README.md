# Independent offline audit — run 48023607667

Controller: **`df3ab9b0735907686ea3da659234d06832de069b`**  
Run: <https://github.com/scottopell/phoenix-ide/actions/runs/48023607667>  
Artifact: **16150059074** (`systemd-prefix65-runtime-followup-df3ab9b0735907686ea3da659234d06832de069b`)

## Bounded verdict

| Obligation | Verdict | Basis |
|---|---|---|
| Original retention integrity | **PASS** | All 27 pre-audit retention entries and all 17 original `runtime-evidence/receipts.sha256` entries verified from bytes. |
| Source bytes equal exact controller Git blobs | **PASS** | All 26 archived regular files compared byte-for-byte with `git show df3ab9b0735907686ea3da659234d06832de069b:PATH`. Per-file SHA256 and Git blob OIDs are in `independent-audit.json`. |
| Standalone original source-archive closure | **FAIL** | Seven runtime provenance inputs are absent from the original tar; reusable workflow and historical renderer input also absent. Original tar unchanged. |
| Original + later supplemental Git source closure | **PASS, semantic repository-recipe scope** | Nine missing exact-controller files now supplied separately, plus the candidate-origin registry separately labelled. Not a new execution or complete external payload. |
| Staged runtime-source provenance | **PASS, with retention limitation** | All 15 `transport.RUNTIME_FILES` entries plus the follow-up entry (16 total) match exact Git blob SHA256s in `cutover/payload.sha256`; seven require the local Git object database rather than source-tar bytes. |
| Tar path/type safety and serial framing | **PASS** | Both archives: unique relative paths, no traversal, backslashes, symlinks, hardlinks, devices or FIFOs. Serial archive bytes/digest equal retained runtime tar; serial report equals archived and standalone evidence. |
| Retained noAVX/candidate/ownership evidence | **PASS, attested** | Two CPU flag sets exclude AVX/AVX2/BMI1/BMI2; identity and payload hash agree with RC39 binding. Exact controller's `/proc` ownership checks reviewed. Not a new measurement. |
| Genuine201 synthetic-fixture provenance | **PASS, bounded** | Frozen201 payload hash, exact source pins, successful migrate-only receipts, output hashes, marker hashes, 201 backup hashes and migration ledgers agree. |
| Retained original-row preservation | **PASS, bounded** | Each case preserves all 3 original conversation rows, 6 message rows and 3 work-scope rows, over every old column, in both pre-runtime and settled snapshots. 201 ledger is preserved as 202 ledger prefix. Not an all-table preservation test. |
| Foreign-product / work-scope mismatch / archived-child refusal | **PASS** | Actual provider requests contain native error; settled SQLite has exactly one matching error result, no new runs/instructions, unchanged entire run table, one final response and idle parent in each case. |
| In-flight restart and native settlement | **PASS** | Actual child inference request, no-response barrier, dispatched/nonterminal inflight snapshot, recorded SIGKILL(-9), same run/claim after reopen, one accepted native result and idle parent. |
| Exact-origin replay qualification | **NOT PROVEN** | No deliberate duplicate invocation of the same origin call. Settlement is not replay. |
| Full qualification / deployment gate | **FALSE / NOT QUALIFIED** | Runtime-only evidence. Summary remains `pending`; GitHub workflow conclusion is `failure`. |

**Do not turn the bounded runtime component PASS into an unqualified audit PASS or full-gate approval.** The original retention closure failure remains real. A later, separately labelled Git reconstruction now supplies the missing source dependencies; it does not alter the originally uploaded artifact or constitute newly executed run evidence (see below).

## Evidence actually inspected

No network requests, dispatches, servers, VM operations or live databases were used. Archived code was read, not executed. All archive members were validated first, then regular-file bytes were copied into fresh temporary storage. SQLite was opened using `mode=ro&immutable=1` against the standalone backups, **not** `runtime.sqlite` with its WAL/SHM files.

* Source tar: 35 members / 26 regular files / 439,076 regular-file bytes.
* Runtime tar: 204 members / 140 regular files / 64,875,905 regular-file bytes.
* Both fit the retained export's member/file-size bounds. Counts, archive hashes and detailed observations are in `independent-audit.json`.
* Directly read each case's `provider.jsonl`, `case-evidence.json`, `synthetic-fixture-receipt.json`, `.phoenix-runtime-probe-isolated`, `frozen201-migrate.json`, `runtime201-before-fixture-seed.sqlite`, `before-runtime.sqlite` and `settled.sqlite`; additionally `restart/inflight.sqlite`.
* Every inspected standalone SQLite snapshot passed `PRAGMA integrity_check` and `PRAGMA foreign_key_check`.
* Independently matched case reports to the top-level evidence, and native tool-result fields between actual provider requests and persisted messages. Summary booleans were not treated as sufficient proof.

### Source-archive closure limitation

`independent-audit.json` lists seven missing runtime files and their exact Git OIDs/digests: the `runtime-source-f8aa3c735/fixture-manifest.json`, five `baseline-2da55e5c/candidate-*` receipts, and `lifecycle-550f4a833/test-only-binding.json`. These were checked against exact controller Git blobs and the staged payload digest list, but **their bytes are not in the retained source tar**.

The source tar also omits `.github/workflows/qualify-published-systemd202.yml` (referenced by retained run metadata) and `docs/qa/systemd-prefix65-to201/kvm_lifecycle_probe.sh` (read by the archived renderer). Thus the archive cannot alone reconstruct the controller/recipe closure. Original source-file verification proves included-file equality, not completeness. No original was changed to hide this gap.

### Candidate, CPU and ownership

Candidate: `v0.13.2-rc.39`, Git **`259791e33667eccdebf741d3d3f7ffdf54b77a09`**, SHA256 **`f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8`**.

Retained serial `PHOENIX_CPU202` identity/digest agrees with binding and staged candidate hash. Transport reports `guest_cpu=qemu64`, network/shared-filesystem `none`, concurrency 1, production admission false; QEMU exit is 0.

Archived `runtime_probe.process_check` hashes `/proc/PID/exe`, requires an FD for the exact DB, resolves an IPv4 loopback listening socket inode owned by that PID, and requires a single loopback `ANTHROPIC_BASE_URL`. Retained ownership receipts name PIDs 1585, 1639, 1692; restart first/prekill **1744**, reopened **1769**. The receipts attest successful checks; raw `/proc` listings and executable bytes are not retained here.

### Genuine201 and preservation

Frozen201 source **`2da55e5c055614903922e43ead6c277839c1de60`**, run **47840947541**, artifact **16071325040**, binary SHA256 **`8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704`**.

Each archived export records a successful frozen201 `--migrate-only` before applying synthetic seed SQL. The retained pre-seed DB hash equals its receipt; actual ledger equals the recorded ledger (198 entries, tip 201). Candidate pre-runtime and settled ledgers have 199 entries, tip 202, with the exact 201 prefix. Seed SQL and canonical plan hashes and fixture marker-to-receipt hashes also agree. No ledger was inferred merely from a schema version number.

Preservation means direct old-row comparisons across all 35 conversation, 17 message and 14 work-scope columns. This does not establish arbitrary-table preservation or independently replay the full 65→201→202 migration. The seeded201 physical DB is not a separate retained snapshot, so its receipt hash cannot independently be recomputed from a pristine retained seeded201 file.

### Refusals

For each case the actual provider log has exactly two inference requests: parent kickoff, then the native `continue_subagent` error result:

> `Sub-agent is not available to this parent` (`is_error: true`)

Pre-runtime DB inspection establishes the intended boundary: foreign product for `synthetic-foreign-parent`; same product but different work scope for `scope`; `archived=1` on child for `archive`. The `sub_agent_continuation_parents` view has zero matching rows. Settled DB has no run with the prior run as predecessor and no `sub-agent-continuation:%` instruction. Entire `sub_agent_runs`, `sub_agent_batches` and `continuation_dispatch_intents` tables are unchanged. Each parent has one matching call/result, one synthetic final text and `state_kind='idle'`.

### Restart: what happened and what it proves

1. Provider inference 1 is ordinary parent kickoff; the persisted call uses `synthetic-runtime-continue-call`.
2. Provider inference 2 is a real child request: latest user message contains `Synthetic continuation instruction: return the marker result.`, child advertises `submit_result`. Exactly one `child_barrier_entered` event occurs at step 2.
3. `inflight.sqlite` has child `llm_requesting`, one new continuation run, a non-null initial dispatch claim, null terminal/acceptance fields, and one durably stored continuation instruction. Its run equals the report's prekill run.
4. Exact archived `runtime_followup.run_case` takes that backup, rechecks ownership, invokes `Popen.kill()`, waits for **-9**, and checks that the provider abort/release event is still unset. Receipt records `SIGKILL`, `returncode=-9`, `response_released_before_kill=false`.
5. Exact provider code blocks in `choose()` **before** sending HTTP status or body; only after kill/wait does the runner set the event. It returns `None`, closing the old child connection without an inference response. No response-body transcript or independent syscall trace exists, so this ordering is supported by exact code plus receipts/snapshots, not an independently timestamped packet/kill log.
6. Reopened PID is 1769. Provider inference 3 contains the native, non-error-envelope result `Failed: Sub-agent interrupted by server restart`. Settled DB carries **the identical run ID and identical dispatch-claim timestamp**, now `terminal_cause='runtime_failure'` with non-null parent acceptance. Parent returns one final text and becomes idle; child is failed, not successful.

Run ID:

`continued-run:tool-result:36:8442b92b-3344-41ab-ae52-58c10e776759:synthetic-runtime-continue-call`

Initial dispatch: **1796720049374415**; terminal and parent acceptance: **1796720049633579** (Unix microseconds). The settled origin batch retains assistant message **`8442b92b-3344-41ab-ae52-58c10e776759`** and the exact tool-use ID. There is one new batch/run/instruction/call/result, one child inference request, and no second child request after reopen. These observations support **no observed duplicate** in this run, not a universal exactly-once guarantee.

**An accepted native interruption result is not successful child completion, and is not an exact-origin replay test.** `exact_origin_replay=false` and `full_qualification=false` remain correct. The summarizer deliberately returns 1; retained job steps show the guest step succeeded and the scope-preserving summary step failed. Overall GitHub failure is not evidence that these four runtime cases failed.

## Independently checking this audit

From this directory, verify retained originals and additions:

```sh
shasum -a 256 -c RETENTION-SHA256SUMS
(cd runtime-evidence && shasum -a 256 -c receipts.sha256)
```

For source equality, validate tar members as above; for every regular member compare bytes with `git show df3ab9b0735907686ea3da659234d06832de069b:MEMBER`. `independent-audit.json` gives all OIDs/SHA256s, missing runtime dependencies, pre-audit manifest digest, snapshot hashes, per-case exact native result, run records and ownership receipts.

After safely copying regular runtime-tar members to temporary storage, open `CASE/before-runtime.sqlite`, `CASE/settled.sqlite` and `restart/inflight.sqlite` read-only (immutable standalone backup mode). Useful queries:

```sql
PRAGMA integrity_check;
PRAGMA foreign_key_check;
SELECT version, name FROM _migrations ORDER BY version;
SELECT * FROM sub_agent_runs WHERE predecessor_run_id='synthetic-runtime-child';
SELECT * FROM sub_agent_batches;
SELECT conversation_id, message_id, message_type, content FROM messages
 WHERE conversation_id IN ('synthetic-runtime-successor','synthetic-foreign-parent',
                           'synthetic-runtime-child') ORDER BY sequence_id;
SELECT id,state_kind,archived,product_conversation_id,work_scope_id FROM conversations;
```

For each `provider.jsonl`, inspect the **actual** `event='inference'` request objects (especially `request.messages[-1]`), not merely event counts. Compare the final tool-result's `tool_use_id`, `content`, `is_error` with persisted native result content. Refusals must have two requests; restart must have three, with only step 2 being child inference. Review exact `runtime_followup.py` provider and kill ordering alongside these observations.

The initial audit added this README and `independent-audit.json`. The follow-up reconstruction added the separately labelled supplement and receipts described below. `RETENTION-SHA256SUMS` inventories all files. Original entries were verified unchanged. Artifact ZIP, binary, source schema65 DB, guest image and ISO bytes are not retained here: digest/metadata agreement for those is explicitly not a fresh byte-level re-verification.

## Later supplemental Git reconstruction — not run evidence

At the parent's explicit request after the initial audit, a **separate**
`supplemental-controller-git-source-df3ab9b07.tar.gz` was created from the exact
controller Git objects. The original `runtime-controller-source.tar.gz` was
**not modified** and its standalone incompleteness verdict remains **FAIL**.
Nothing was rerun or fetched: these are later offline reconstruction bytes,
not files newly observed in run 48023607667.

`supplemental-git-reconstruction.json` records the actual `git archive
--format=tar COMMIT PATH...` argument vector, gzip method, archive digest, all
nine paths with exact Git blob OIDs/SHA256/size and `git show COMMIT:PATH`
verification commands. Every supplemental regular member was re-read and
compared byte-for-byte with the exact Git blob. Unique safe relative paths and
regular-file/directory-only member types were checked. Original and supplemental
source sets are disjoint: **26 + 9 = 35** repository files.

**Combined semantic repository-recipe closure: PASS.** Static review traced the
workflow entrypoint and reusable workflow, local and dynamic Python imports,
renderer template reads, guest installation paths and staged source inputs.
All required repository files for this bounded runtime-followup/published-wrapper
recipe are present in the combined archives, with dependency edges documented
in the supplemental JSON. All **27 repository-source payload entries** (including
the manifest's second staging location) match their original payload digests.

One additional staged input has a different true Git origin:
`migrations.rs` was read by `hosted.download` from the **candidate** commit
`259791e33667eccdebf741d3d3f7ffdf54b77a09`, not the controller. Its exact bytes are
retained separately as `supplemental-candidate-registry-259791e33.rs`, with true
source commit/path/OID/command/hash. Its SHA256 is
`114956ed7f168f189effcb362b8f128290536326eda1ce9a5d95e0510dd824f1`, equal to
the original payload entry. The controller's registry has a different digest
(`8c72c24fa75fffb940c5b36d0221ec0c57a9a1d3adc2f26875088eff438ba38f`);
substituting it would falsely claim reconstruction. This separate candidate file
is **not** labelled as a controller Git blob.

All **41 payload entries** are accounted for in the supplemental JSON: 27
repository-source mappings, one candidate registry, seven external inputs and
six generated outputs. This is a semantic **source/recipe** closure, not a
self-contained runnable checkout, Rust build closure or byte-for-byte complete
external payload. Candidate/predecessor/frozen binaries, schema65 DB and three
Debian packages remain external hash-pinned inputs; generated metadata,
controller/case-name files and rendered scripts are described by the exact
recipe and original hashes, not retroactively recreated. Frozen201 provenance
uses fresh GitHub metadata. No claim is made to reproduce that original output
without those external inputs. Images, ISO, toolchains and Actions execution
are outside this Git-source closure. The original runtime verdict, accepted
interruption (not child success), exact-origin replay limitation and false full
gate are unchanged.

### Exact missing paths for future workflow archive repair

Add these **nine explicit paths**, not whole historical receipt directories:

```text
.github/workflows/qualify-published-systemd202.yml
docs/qa/systemd-prefix65-to201/kvm_lifecycle_probe.sh
docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-build-manifest.json
docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-identity.txt
docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-metadata.json
docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-semantic-report.txt
docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-sha256.txt
docs/qa/systemd-prefix65-to201/receipts/lifecycle-550f4a833/test-only-binding.json
docs/qa/systemd-prefix65-to202/receipts/runtime-source-f8aa3c735/fixture-manifest.json
```

Also retain the staged candidate-origin `migrations.rs` with its true source commit, rather than assuming the controller registry is interchangeable. The supplemental JSON provides the complete dependency mapping and commands.
