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

`fixtures` downloads only the separately pinned historical v0.12.0 Linux
predecessor, verifies its hash/size/embedded identity, runs it in a temporary
allowlisted synthetic environment to create schema65, and invokes the frozen
historical fixture population functions. It never downloads or executes rc38.
The fixture retains its actual source65 ledger and a checksum/provenance manifest;
no migration ledger rows are stamped or removed. This is **not** a genuine201
continuation fixture.

`render` calls the prepared202 renderer, preserving its exact historical QEMU
invocation, eight sequential fresh-overlay cases, KVM-only admission, owned-process
cleanup, real reboots, read-only ISO payload and no NIC/shared filesystem. No
secrets or host network configuration are copied into guests. Host GitHub tokens
are scoped to the two download/export steps only.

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

## Deliberately pending full qualification

`runtime_probe.py` is not packaged/executed as a full runtime test. The genuine201
benign parent/child/successor fixture and its authenticated migration provenance
are absent; candidate reopen/provider orchestration, exact-origin retry
deduplication, foreign/scope/archive refusals, and second-pass zero-pending proof
are not integrated. Creating fake201 by deleting/stamping ledger rows or inserting
a simulated runtime result would not satisfy those obligations.

Consequently `summarize` always writes `status: pending`,
`successor_runtime_delivery: false`, `full_qualification: false`, and exits1.
Even eight genuine lifecycle passes leave the workflow non-green with a concrete
runtime blocker. Missing/failed case receipts also appear in the summary. This is
partial hosted lifecycle/CPU evidence, **not** full published202 qualification or
Homelab authorization.

Offline tests: `tests/devpy/test_systemd_prefix65_to202_hosted.py`; full Python lane:
`PHOENIX_CHECK_WORKERS=1 ./dev.py check --all --lanes devpy`.
