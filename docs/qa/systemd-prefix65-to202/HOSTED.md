# Hosted published rc39 qualification orchestration

`qualify-published-systemd202.yml` is manual-dispatch-only. Writing this workflow
or running its offline tests does **not** authorize or perform dispatch, downloads,
VM execution, publication, merge or production activity.

## Reviewed inputs required before dispatch

The parent/release-verification owner supplies checked-in `release-binding.json`.
In addition to `binding.py`'s contract, `hosted.py` requires the exact source
`259791e33667eccdebf741d3d3f7ffdf54b77a09`, tag `v0.13.2-rc.39`, and
`verification.asset_sha256`: a mapping containing exactly these three filenames
and their independently authenticated SHA-256 constants:

- `phoenix_ide-x86_64-unknown-linux-musl`
- `phoenix_ide-x86_64-unknown-linux-musl-debug`
- `SHA256SUMS`

The executable pin must equal the binding's `asset_sha256`. The workflow downloads
only those official rc39 assets, checks each against the reviewed constants, then
cross-checks the executable/debug entries in the authenticated `SHA256SUMS`.
The parent authenticates release run `47967451269`, attempt `2`, source/tag,
provenance and executable/debug BuildIDs; the orchestration does not invent a
replacement identity or use a PR build. The original production helper must expose
the exact published202 constants. Missing binding/helper gates fail before any
asset fetch. The complete registry is extracted from the pinned Git source object
and checked byte-for-byte and as all 199 ordered version/name pairs through202.

## Fixture and isolation boundary

`fixtures` authenticates and stages the successful standalone synthetic65 input
from artifact `16131654519` of run `47980601645`, controller `f8aa3c73504c44c100f2f82b08ad8ccd1905afc4`.
Fresh metadata, archive size/digest and bounded regular-member hashes bind the
original database, manifest and historical executable before staging. It does
not freshly regenerate a timestamped database and pretend its bytes match a
historical pin. No migration ledger rows are stamped or removed.

The separately authenticated frozen201 executable is a fixture exporter only,
never a candidate pin. Inside the isolated guest it migrates a read-only backup
of that exact synthetic65 input to genuine201, then applies the pinned benign
parent/child/successor seed transaction. The exact official rc39 executable owns
the201→202 candidate migration. No rc38 executable or user data is used.

`render` calls the prepared202 renderer, preserving its exact historical QEMU
invocation, eight sequential fresh-overlay cases, KVM-only admission, owned-process
cleanup, real reboots, read-only ISO payload and no NIC/shared filesystem. No
secrets or host network configuration are copied into guests. Host GitHub tokens
are scoped to the authenticated download/staging steps only.

The existing CPU is `qemu64` for all eight cases. An additional guest exporter
checks every observed CPU's flags for absence of AVX, AVX2, BMI1 and BMI2; hashes
the original candidate bytes; runs their `--build-identity`; and exports those
observations through the private virtio evidence channel. The host retains them
as `cpu202.json`. Successful forward migration cases additionally require the
complete ordered202 ledger in their semantic report. Premarker rollback and
intentional recovery refusals retain their existing boundary-specific ledger
checks rather than pretending they committed a full forward migration.

The workflow archives the exact historical and new recipe source, helper,
checked-in binding, rendered transport, source checksums, actual schema65 fixture
inputs and original per-case receipts/journals. The original201 recipes and
receipts are not edited. The inline CPU exporter is covered by the archived
rendered transport and its checksum, not silently substituted into a guest module.

## Observed runtime integration attempts

- `fcdc6d5b1`, [run47994792185](https://github.com/scottopell/phoenix-ide/actions/runs/47994792185): all eight guests refused root-owned recipe admission. Preserved ISO ownership was the staging defect; no runtime or lifecycle pass is claimed.
- `0f7c5f497`, [run47996824507](https://github.com/scottopell/phoenix-ide/actions/runs/47996824507): ownership fix passed; seven expected non-cutover lifecycle reports. Cutover setup failed before candidate runtime; real-input reproduction found the wrong genuine201 metadata document, while guest Python3.10 masked the original error with unavailable `ExceptionGroup`.
- `a5497c3a8`, [run47999882630](https://github.com/scottopell/phoenix-ide/actions/runs/47999882630): seven expected lifecycle reports and a bounded original failure runtime archive. Genuine201 export and RC39 migrations completed, but the candidate API rejected the seed's unsupported model; the synthetic provider separately rejected startup discovery. Separate exact-controller ordinary CI passed. The archive directory matches the journey directory; the suspected path mismatch was not a defect.
- Corrected controller `556860053`, [run48004144427](https://github.com/scottopell/phoenix-ide/actions/runs/48004144427): failed after discovery/first inference. Original database inspection proves the synthetic prior child had no submit_result message; the candidate refused continuation, then the strict provider rejected the parent error-result request. It selects an RC39 built-in model and accepts only exact GET `/v1/models` discovery, separately from exactly three inference requests. Integrated local checks, Python3.10 tests, the genuine201 Rust fixture regression and independent diff review passed; no hosted component pass is claimed. Exact-controller ordinary CI48004140762 succeeded.
- [48009354116](https://github.com/scottopell/phoenix-ide/actions/runs/48009354116), controller `44648f334`: all eight lifecycle cases and synthetic runtime component passed after seeding the valid explicit submission call/receipt. Three inference POSTs delivered the result; graceful idle reopen preserved the same durable identities. Full-qualification gate still failed as required. Original archives/87 verified receipt entries/source equality and independent audit limits are under `receipts/runtime-44648f334/`; ordinary CI48009574272 was cancelled with Rust jobs incomplete, not an overall pass.

Original failures, source closures, ZIP metadata and receipt checksums are retained
in the matching `receipts/runtime-<controller>/` directories. Expected refusal
results count only for their named lifecycle boundaries, not runtime completion.

## Runtime-only follow-up results

The `runtime202` dispatch reuses the existing disposable no-AVX guest and exact
release/fixture pins without rerunning the eight passing lifecycle cases.

| Controller / run | Observed outcome |
| --- | --- |
| `9469d9890` / [48019664609](https://github.com/scottopell/phoenix-ide/actions/runs/48019664609) | Failed runner triggered inherited bootstrap shutdown before report export; no individual runtime verdict recovered. |
| `af1b079d1` / [48020975089](https://github.com/scottopell/phoenix-ide/actions/runs/48020975089) | Export retained; all four ordinary kickoff calls rejected missing synthetic CWD before inference. Harness setup failure, not an external gate. |
| `df3ab9b07` / [48023607667](https://github.com/scottopell/phoenix-ide/actions/runs/48023607667) | All four runtime cases pass; full gate deliberately false. |

The final component's artifact is `16150059074`. Independent audit in
`receipts/followup-df3ab9b07/` reads actual provider requests and standalone SQLite
snapshots, not just its summary. Foreign/scope/archive refusals contain the native
unavailable-child error and create zero new runs/instructions. Restart observes
a real child inference blocked before response, a durably dispatched nonterminal
run, owned-process SIGKILL/-9 before release, then identical-run native interruption
settlement accepted by the idle parent. One child request and one instruction/result
are observed, with no redispatch. This is failure settlement, not child success.

All original receipts remain unchanged. The final run's original 26-file source
archive is not a complete recipe closure: nine repository inputs were omitted.
A separate exact-controller Git archive and separately origin-labelled candidate
registry supplement semantic reconstruction. Neither is new executed evidence or
a self-contained copy of external binaries/images/toolchains. The independent audit
records these limits; no passing case was rerun to repair archive retention.

Local validation for the corrected controller: 15 focused follow-up tests and
`PHOENIX_CHECK_WORKERS=1 ./dev.py check --lanes devpy,spec-shape,cargo-fmt`
passed. Ordinary CI outcomes are recorded separately in `receipts/followup-ci/`;
local Python checks are not Rust CI coverage.

## Deliberately pending full qualification

The cutover adapter integrates a guarded runtime **component**: genuine201 seed,
exact rc39 migration and zero-change second pass, owned candidate/provider
processes, successor continuation/delivery, and reopen after idle. A bounded
archive carries its original private receipts through the serial channel; host
validation checks archive/report consistency without filesystem extraction.
Implementation and local mocks do not establish that the component actually ran.
See the README's exact-controller receipts for observed execution.

Full qualification still needs shipped exact assistant/tool-origin admission
replay and separate restored-copy/on-host admission. The follow-up closes only the
ordinary refusals and in-flight restart settlement gaps. No supported external
exact-origin admission replay seam was found in the inspected exact-RC39 route,
CLI and startup paths; this is a bounded inspection result, not universal proof
of impossibility. Three exact-source database tests pass, but neither those tests
nor real restart receipt settlement re-dispatches the same admitted origin through
the shipped runtime. A separately commissioned test-only internal native-handler regression now passes
on exact published RC39 source while preserving transcript/assistant/tool identity
and input. It checks same-receipt replay without observed new durable effects or
activation/kick and changed-budget rejection in live/unactivated and terminal
states. `receipts/replay-runtime-source-rc39/` retains pristine source/tree separately
from the test patch, raw results and independent review. This strengthens only
source-level proof; neither the release nor shipped external replay gate changed.
See also `receipts/replay-source-rc39/`. Duplicate HTTP chat or an idle restart is not
equivalent; substituting a modified candidate or stamping simulated results would
not satisfy the contract.

Consequently `summarize` always writes `status: pending`,
`successor_runtime_delivery: false`, `full_qualification: false`, and exits1.
Even eight genuine lifecycle passes leave the workflow non-green with a concrete
runtime blocker. Missing/failed case receipts also appear in the summary. This is
partial hosted lifecycle/CPU evidence, **not** full published202 qualification or
Homelab authorization.

Offline tests: `tests/devpy/test_systemd_prefix65_to202_hosted.py`; full Python lane:
`PHOENIX_CHECK_WORKERS=1 ./dev.py check --all --lanes devpy`.
