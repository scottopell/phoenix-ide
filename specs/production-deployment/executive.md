# Cross-Platform Production Deployment — Executive Status

## Current reality

Backend selection is native launchd on macOS, systemd on Linux with systemd, and
the persistent same-user supervisor otherwise. Exact checked local HEAD and
checksummed published releases remain ordinary sources. Candidate identity is a
complete 40-character SHA and exact package version; activation belongs to an
independent backend owner and durable status remains authoritative.

macOS now uses protocol 2 and candidate-owned migration once, with failed
ownership/evidence retained for manual recovery after disruption. The launchd
executive and ADR-230 account for the withdrawn prepared, paired, current-schema,
refresh, repair, rollback, finalization and replay contracts and their tests.
Installed-state restart remains unchanged. Active macOS deploy/restart markers
always block a new operation until owner release or explicit operator resolution.

Linux ordinary runtime-artifact rollback is unchanged. Exact protected systemd
published/prepared admission under REQ-PD-023–027/029 retains fixed candidate and
registry/receipt pins, preserved installed configuration, persistent both-unit
inhibits, offline pristine backup and isolated rehearsal, durable live marker and
candidate-only post-marker recovery. REQ-PD-033 replaces the CPU-incompatible
RC38 prefix65-to-201 sibling pins with the exact official RC39 prefix65-to-202
candidate (ADR-366); RC4 and prepared pins and protocols remain unchanged.
Official release provenance is verified: workflow run `47967451269`, attempt 2,
success, source `259791e33667eccdebf741d3d3f7ffdf54b77a09`, tag
`v0.13.2-rc.39`, Linux payload SHA-256
`f1b6f4ad2b19513918c6fcdc5a79bd1746fea7fdce09bf824b4637c36f6107c8`.
The exact registry SHA-256 is
`114956ed7f168f189effcb362b8f128290536326eda1ce9a5d95e0510dd824f1`:
199 entries spanning 1–202, holes 99/154/157, terminal
`(202, subagent_successor_parent_access)`. The independently verified official
ELF/debug pair has debug SHA-256
`36eb4c3a5ff7cd0d40b74a3db814a69afcbeb9b72ebb50f286ffd4fb76c86da9`
and BuildID `ecb0ae9149a1c38f94fd7a0a80bbab5dff4bbe7e`.
Published202 run `47980601645` at controller
`f8aa3c73504c44c100f2f82b08ad8ccd1905afc4` supplies eight passing disposable
KVM/qemu64 no-AVX lifecycle cases: exact official candidate identity, synthetic
65→202 migration/data assertions, both-unit fences, cutover, orderly reboot,
actual migration68 failure at prefix67, explicit fixture-only repair and retained
CLI forward recovery/refusals. Original receipts and scope limits are retained in
`docs/qa/systemd-prefix65-to202/receipts/lifecycle-f8aa3c735/`.
The workflow deliberately fails its final summary: full successor-runtime delivery,
reopen/restart, exact-origin retry deduplication and negative-authority journeys
are missing. Original postmigration DB/proof objects are not retained for independent
requery. This is **not full qualification or live readiness**; separate host admission
is also outstanding. Historical RC38/macOS results do not transfer to this candidate.
Ordinary systemd still rejects pending
migrations before handoff. Bare Linux retains authenticated supervisor ownership,
startup digest matching, direct-child identity, stop semantics and reboot guidance.

## Requirement coverage

| Requirements | Current implementation / verification |
| --- | --- |
| REQ-PD-001–009,011–017 | Backend selection/source preparation, independent ownership, exact verification and durable status; backend-specific tests and disposable harnesses |
| REQ-PD-010 | Ordinary Linux runtime-artifact rollback; no database compatibility claim |
| REQ-PD-021,023–027,029 | Existing exact protected Linux contracts preserved; previously reported systemd focused suite 32 tests passes |
| REQ-PD-033 | Exact RC39 identity and eight no-AVX disposable migration/systemd/reboot/recovery cases verified in run47980601645; full successor-runtime/retry/refusal and separate host gates pending; not live-ready |
| REQ-PD-018–020,022,028,030 | Withdrawn macOS routes; ADR-230 |
| REQ-PD-032 | `TimeoutStopSec` from `SERVICE_STOP_TIMEOUT_SECS` (45) in the generated unit; systemd helper transition default 60 s; `test_service_managers_allow_shutdown_its_drain_and_helpers_outwait_them`. Applies from the next deploy. |
| REQ-PD-031 | Protocol-2 launchd helper, 21 helper and 60 installer tests; explicit manual recovery and 32 UI tests |

Reported focused Linux results are systemd 32 and bare 21 tests passing. macOS
helper/installer/restart/harness evidence and explicit test-retirement accounting
are in `specs/launchd-deployment/executive.md`. No new source was deployed;
production remains `9c5d471d`. These focused results do not substitute for full or
hosted qualification.

## Operator surface

Ordinary commands are `prod deploy`, `prod deploy --release TAG|latest`,
`prod status` and `prod stop`. Positional versions and `prod set`/`prod unset`
reject with configuration guidance. macOS restart preserves installed state;
bare Linux restart snapshots configuration through its supervisor; systemd has
no `prod restart` surface. The exact protected Linux modes and
`prod recover-systemd-current TXN` retain their existing requirements and
`SYSTEMD.md` guidance. There are no macOS schema-specific recovery commands.
