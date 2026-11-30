# Deployment Info — Executive Summary

## Scope and Boundary

This spec governs the **"About this deployment" page** — a read-only diagnostic
view reachable from the conversation-list settings surface that answers "what
exactly is this running instance, where does it keep its data, and how much of
the machine is it using right now?"

**In scope:**
- Build identity: version, full embedded git SHA, uptime, start time; compact
  presentation may abbreviate the SHA while title and accessibility text retain it
- Authoritative runtime ownership from live socket-activation or authenticated
  bare-supervisor evidence
- Network binding and TLS posture (mode, cert/key/CA paths, auto-mode hosts,
  socket activation)
- A live managed-resource monitor with a focused resource endpoint, host and
  managed totals, per-category attribution, per-process rows, and bounded
  client-side recent history
- Demand-driven request coalescing shared with Work Scope health and process inspectors, so overlapping consumers reuse one timestamped native-process observation generation
- On-disk locations with sizes for small owned artifacts, paths-only for large
  caches, and a stable row for the attachment store
- The structured-log sinks and bounded fatal destination — paths only, never
  contents
- Read-only managed-worktree drilldown, with an owning conversation link for live
  Phoenix-managed worktrees

**Owned by other specs:**
- `specs/api/` — the HTTP router, JSON-handler pattern, and registration of the
  deployment endpoints
- `specs/auth/` — the password middleware that gates the deployment data
  endpoints
- `specs/conversation-ui/` — the settings dropdown and conversation-list chrome
  the page entry attaches to
- `specs/process-inspector/` — the shared process-sampling primitives reused for
  managed bash attribution

**Explicitly out of scope:**
- Rendering log file contents (path/sink only)
- A general-purpose monitoring backend or server-history API/UI. The live monitor
  keeps a small in-browser rolling window; the bounded resource flight recorder
  retains separate private diagnostic frames without a query surface.
- Attribution for Browser, tmux server, or MCP native processes until those
  subsystems surface process identity; shell-mode terminal process groups are attributed

## Why It Exists

The operator of a Phoenix instance — frequently the same person running it on
their own machine — needs to confirm what is actually running and where its bytes
live without dropping to a shell to read env vars, `du` the data directory, or
`ps` the process. The running process already knows its build, its binding, its
TLS configuration, and its data layout, and can sample both its host environment
and the native processes Phoenix manages. Surfacing those facts in one
read-only page turns a multi-command investigation into a single glance, while
staying safe to open because ordinary inspection changes nothing.

## Bounded resource flight recorder

`run_server` attempts initialization from `PhoenixRuntimeEnvironment::data_dir`
before DB open. Existing startup/fatal ordering is unchanged; initialization failure
emits a fixed code and does not fail startup. Initialization first prepares the typed
data parent with ordinary directory creation, leaving existing permissions unchanged.
The storage leaf requires an owned data parent without group/other writes and never
repairs unsafe storage.
`sampling::spawn_sampler` starts after AppState, sleeps at least 60 seconds after
each attempt, and ends on storage failure without retry.

The recorder shares `ResourceMonitor::observe` and `deployment::resource_summary`
with About. Current RSS comes from the existing sysinfo process refresh, separately
from Linux PSS/macOS physical footprint. Swap uses the existing host refresh; an
ambiguous zero total is null because sysinfo cannot distinguish no swap from a failed
read. Pressure, lifetime RSS maximum and SQLite code remain null. Runtime-map
`try_read` reports only live materialized handles, not queued work. Disk bytes reuse
the deployment space provider, retaining only database/data/temporary role values.

Schema version 2 uses compact keys: `v` version, `q` sequence, `i` process identity
(`p` PID, `t` Phoenix startup Unix milliseconds or null when unknown), `x` sample, `f` eleven fixed
failure-delta slots, and `z` four recorder-drop slots. In `x`: `k` phase (`s` startup,
`r` running), `t` sample Unix milliseconds or null when unavailable, `u` process uptime milliseconds, `h` host
uptime seconds, `g` generation Unix milliseconds or null, `d` disk Unix milliseconds or null, `m`
proportional source (`p` Linux PSS, `f` macOS footprint, `u` unsupported), `r` current
API RSS bytes, `p` API proportional bytes, `l` lifetime maximum RSS bytes, `b` host
total/available/swap-used/swap-total bytes, `v` pressure, `s` disk available bytes by
database/data/temporary role, `a` deduplicated managed proportional bytes, `n`
observed managed PID count, `w` live materialized handles, `e` latest known boundary
failure Unix milliseconds, and `c` SQLite extended code. Pressure reserves `n/w/c`
enum values but has no supported sampler. Failure/drop slot order is specified by
REQ-DEPLOY-007d; null means no reported positive delta, not proof of zero or coverage.

Writer baselines advance only after append and sync. In-memory sampled, queued,
appended and committed counters remain distinct; a surviving frame does not prove
pre-crash sync. Startup phase, identity and host/process uptime offer restart evidence
without inventing boot IDs, missing samples, gap durations or peaks. No DB scan,
paths, process names, source identifiers, error strings or secrets are retained.

Verification: native tests/builds remain **unrun** under the resource gate. Added
source regressions cover first-launch parent preparation and pre-DB ordering, unknown
startup/sample/generation/disk timestamp null serialization, unavailable samplers, shared About projection/dedup, metric
separation, fixed disk roles, restart/reboot evidence, closed serialization allowlists,
cadence/terminal writer failure, committed delta progression, and the full-width frame
bound. Standalone rustfmt/diff and static source/serialization inspection are the
only validation performed for this integration.

## Current Reality

| Requirement | Status | Notes |
|---|---|---|
| **REQ-DEPLOY-001:** Reach "About this deployment" from settings | Implemented | `ui/src/components/SettingsDropdown.tsx` links to the route rendered by `ui/src/pages/AboutDeploymentPage.tsx`. |
| **REQ-DEPLOY-002:** Report build identity and uptime | Implemented | `crates/phoenix-ide/build.rs` embeds a full 40-character commit SHA for known modern builds; `crates/phoenix-ide/src/api/deployment.rs` exposes that complete value in `BuildInfo` with version and uptime facts. Compact UI surfaces render a 12-character prefix while retaining the complete identifier in title and accessibility text. |
| **REQ-DEPLOY-002A:** Report authoritative runtime ownership | Implemented | `api::installation_ownership` classifies live launchd/systemd socket activation and authenticated bare-supervisor direct-child evidence into one typed snapshot. `/api/deployment` exposes it, and release-update backend eligibility derives from the same value; absent, conflicting, unreadable, development, and unsupported evidence remains explicit. |
| **REQ-DEPLOY-002AA:** Expose optional launch-instance identity | Implemented | `crates/phoenix-ide/src/api/deployment.rs` threads the launcher-provided `PHOENIX_INSTANCE_ID` through `DeploymentInfo.instance_id` without synthesis, and `macos/Phoenix/Phoenix/Configuration.swift` decodes it as an optional typed field used by bundled-sidecar identity verification. Coverage: `ConfigurationTests.testDeploymentInfoDecodesOptionalInstanceID` verifies decoding and `ServerManagerHelpersTests.testBundledDeploymentMustMatchExactLaunchInstance` verifies acceptance/rejection against the exact launch UUID. |
| **REQ-DEPLOY-002B:** Present deployment identity and browser access context | Implemented | The primary deployment summary presents running version/commit, proven ownership, and local-or-remote browser access as separate facts. Remote access retains diagnostics while explaining the host boundary before local-only actions. |
| **REQ-DEPLOY-002C:** Make diagnostic freshness and refresh scope explicit | Implemented | Deployment facts, visible-page resource observations, and disk inventory show independent freshness/sample times and scope-labeled refresh controls. Failed refreshes retain and label last-good snapshots as stale; absent snapshots are unavailable. |
| **REQ-DEPLOY-003:** Report network binding and TLS configuration | Implemented | `DeploymentInfo.network` carries bind address, socket activation, and `TlsInfo`; `AboutDeploymentPage` renders plain HTTP explicitly when TLS is disabled and shows cert/key/CA/hosts when enabled. |
| **REQ-DEPLOY-004:** Report live managed-resource and host usage | Implemented | `GET /api/about/resources` returns `AboutResourcesSnapshot` with host metrics plus managed totals and category rows. API, Bash process groups, and shell-mode terminal process groups are attributed with native PID/start identity; Browser, tmux-server, and MCP gaps remain explicit with reasons. Per-process proportional-memory failures are debug-logged, and managed totals include both `process_count` and `deduplicated_pid_count`. |
| **REQ-DEPLOY-004A:** Poll live resource data while the page is visible | Implemented | `ui/src/pages/AboutDeploymentPage.tsx` polls with `RESOURCE_POLL_MS = 1_000`, skips initial, timed, and manual resource fetches while `document.visibilityState !== 'visible'`, triggers an immediate fetch on `visibilitychange` back to visible, skips overlapping automatic polls, lets an explicit user refresh supersede and abort an active sample, and ignores completions from unmounted or obsolete requests. |
| **REQ-DEPLOY-004B:** Maintain bounded rolling history and rollups | Implemented | The UI keeps up to five minutes of good samples via `appendResourceHistory` and `RESOURCE_HISTORY_RETENTION_MS = 5 * 60 * 1_000`, then derives current/average/peak CPU and memory rollups with `computeResourceRollups`. Charts and summary cards read from that bounded client-side history. |
| **REQ-DEPLOY-004C:** Preserve last-good semantics across refresh failures | Implemented | On fetch failure, `fetchResources` leaves `sample` and `history` intact, marks `stale: true` when a prior sample exists, and surfaces the error as `Live data stale — …`. When no sample exists yet, the page shows the error without fabricating data. |
| **REQ-DEPLOY-004D:** Keep deployment facts and live resource monitoring separate | Implemented | `GET /api/deployment` carries build, network, log, and locality facts without a parallel resource snapshot; `GET /api/about/resources` is the deployment-wide CPU, memory, load, and managed-process telemetry contract (WorkScope summaries use `../work-scope-load/`); and `GET /api/deployment/disk` owns explicit disk sizing. Deployment-facts and disk refreshes re-sample only their owning endpoints, while visible-page resource observations refresh independently on their demand-driven cadence. |
| **REQ-DEPLOY-005:** Report on-disk locations and their sizes | Implemented | `GET /api/deployment/disk` returns `DeploymentDiskInfo` with typed `DiskSize` variants, aggregate managed-worktree sizing, and per-worktree rows with typed disposition. The UI keeps disk loading/error state separate from the live resource monitor. |
| **REQ-DEPLOY-005A:** Observe available filesystem space independently | Implemented | Authenticated `GET /api/deployment/observations` samples available-to-process bytes through statvfs over static DB/data/tmp/log locations, deduplicates filesystem device identities, preserves sampled ancestors and explicit per-location errors, and performs no DB reads or recursive sizing. `OperationalObservations` provides independent manual refresh, sample age, a 1 GiB warning threshold, and last-good/stale behavior. |
| **REQ-DEPLOY-006:** Surface logging destinations, never their contents | Implemented | `LogInfo` reports stdout, process-rotated structured-file, and bounded fatal-diagnostic destinations from one immutable process configuration, and the page renders their facts only. Development, bare, and launchd launchers retain bounded output separately for failures that happen outside the running logger. |
| **REQ-DEPLOY-006A:** Observe persistence-boundary and diagnostic-sink failures | Implemented with exporter capability limit | Fixed process-local atomic count/time observations cover the existing fatal authority boundary, underlying structured-file/stdout Write and flush errors, fatal diagnostic failures, and OTLP export results. Nonblocking queue drops remain separate. The fence supplies its existing exact static boundary without a second authority representation. Datadog's SDK exposes no exporter injection/callback, so its failure-observation capability is explicitly unavailable; its existing pipeline is preserved. Counters reset on process replacement and do not prove health or own runtime correctness. |
| **REQ-DEPLOY-007:** Freshness of sampled values | Implemented | `DeploymentInfo`, `DeploymentDiskInfo`, and `AboutResourcesSnapshot` all carry `sampled_at`; the UI distinguishes deployment-facts refresh, disk refresh, and continuous resource sampling rather than serving one cached omnibus snapshot. |
| **REQ-DEPLOY-007b–007d:** Bounded autonomous private resource evidence | Implemented; native validation pending | Nonfatal pre-DB initialization, shared monitor projection, fixed-role disks, nonblocking live handle count, fixed failure/drop deltas with post-sync baselines, and compact typed frames. Native tests are authored but unrun under the resource gate. |
| **REQ-DEPLOY-007e:** Pool and runtime flight record | Implemented | Tested with the pool exhausted, the runtime blocked, and both at once. The wiring from the production fence to process exit has no end-to-end test. Cost measured once, in a debug build. |
| **REQ-DEPLOY-008:** Keep managed worktree disk inventory read-only | Implemented | The disk drilldown exposes no leftover cleanup action. `retired_disk_cleanup_endpoint_leaves_worktree_and_registration_intact` checks that an owner-authenticated POST to the retired endpoint is rejected without removing the checkout or changing its registration. |

## Behavioural Specification

Observation verification: injected Write/flush and exporter failures exercise the
process-local counters without a subscriber or persistence; a repeated-fence-close
regression verifies one fatal observation per fence. Filesystem tests cover
deduplication, zero/threshold values, explicit errors, existing-ancestor fallback,
and a successful location after another location on the same filesystem fails.
The authenticated route remains usable with the SQLite pool closed and leaves
runtime admission unchanged. `OperationalObservations.test.tsx` and
`AboutDeploymentPage.test.tsx` cover rendering, warning/error/stale/refresh states,
exporter capability distinctions, and availability when facts and inventory fail.

No Allium spec accompanies this feature. The page composes read-only endpoint
fetches, but it does not introduce a new
state machine or lifecycle whose invariants would benefit from an Allium layer.
The normative artifacts here are `requirements.md` plus the Rust/TS wire types
exported from `crates/phoenix-ide/src/api/deployment.rs` into `ui/src/generated/`.

## Cross-Spec Cross-References

- `specs/api/`: the deployment endpoints are registered in the shared router:
  `GET /api/deployment`, `GET /api/about/resources`, and `GET /api/deployment/disk`.
- `specs/auth/`: the deployment data endpoints are behind the password
  middleware; the SPA route can load the shell, but data fetches remain gated.
- `specs/conversation-ui/`: the "About this deployment" entry lives in the
  settings dropdown mounted in the conversation-list chrome.
- `specs/process-inspector/`: bash resource attribution reuses the shared
  process-sampling machinery for CPU/process-count/PSS-style memory sampling.
