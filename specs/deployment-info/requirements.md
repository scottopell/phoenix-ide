# Deployment Info

## Scope

A read-only "About this deployment" page reachable from the settings surface in
the conversation list. It answers one operator question: *what exactly is this
running instance, where does it keep its data, and how much of the machine is it
using right now?*

The page provides deployment diagnostics. Every
value it shows is a fact the running process already knows or can measure: build
identity, runtime ownership, runtime configuration (network binding, TLS), live
resource usage, on-disk locations with their sizes, and the path to the log file.

Logs are surfaced as a **path only** — the page never renders log contents.

## User Story

As the operator of a Phoenix instance (often myself, on my own box), I open a
session and want to confirm what's actually running and where its bytes live —
without SSHing in to read env vars, `du` the data directory, or `ps` the
process. I need Phoenix to tell me:

- Which version and exact build (git SHA) this is, and how long it's been up
- Which runtime owner, if any, manages this process
- What address/port it's bound to and whether TLS is on, in which mode, with
  which cert/key
- How much memory and CPU the process is using right now, against the machine's
  totals
- Where on disk it stores its database, certs, extracted skills, credential
  files, and caches — and how big each of those is
- Where the log file is, so I can go read it myself

## Transparency Contract

The page must let me confidently answer:

1. Is this the build I think it is? (version, git SHA, uptime/start time)
2. Who owns this running process? (managed backend, development, unmanaged,
   ambiguous, or unsupported)
3. How is it reachable, and is the connection encrypted? (bind address, port,
   TLS mode + cert/key paths)
4. Is it healthy on this machine right now? (process memory, CPU, system totals)
5. Where are its bytes, and how many? (on-disk locations + sizes)
6. Where do I go to read what it logged? (log file path)
7. When a launcher owns one exact Phoenix child, can it prove which responding
   deployment instance it actually launched? (optional typed instance identity)

Each numbered question maps to one or more requirements below.

---

## Requirements

### REQ-DEPLOY-001: Reach "About this deployment" from settings

THE SYSTEM SHALL provide an "About this deployment" entry within the settings
surface reachable from the conversation list

WHEN the user opens that entry
THE SYSTEM SHALL render a dedicated read-only page (its own route) showing the
deployment facts described by REQ-DEPLOY-002 through REQ-DEPLOY-006

THE SYSTEM SHALL NOT expose controls in the disk inventory that remove worktrees

**Rationale:** The existing settings menu is a floating dropdown sized for a few
toggles. "About this deployment" is a dense read-only report, not a control, so
it gets its own page rather than crowding the dropdown. The disk inventory lets operators
inspect leftover usage without changing checkouts or Git registrations.

---

### REQ-DEPLOY-002: Report build identity and uptime

THE SYSTEM SHALL display:

- The application version (the crate version, e.g. `0.8.1`)
- The build identifier compiled into the binary: a full 40-character lowercase
  git commit SHA when the commit is known, with an optional `-dirty` suffix for
  a locally modified build
- Process uptime
- The wall-clock time the process started

THE SYSTEM SHALL preserve the complete embedded build identifier in deployment
and version APIs.

WHEN a presentation surface abbreviates a known git SHA for visual display
THE SYSTEM SHALL limit that abbreviation to presentation
AND SHALL retain the complete embedded build identifier in the element title
and accessible name.

WHEN the build identifier is unavailable at compile time
THE SYSTEM SHALL display the build identifier as `unknown` rather than omitting
the field.

**Rationale:** "Which build is this?" is the first question when a deployment
misbehaves. Version alone is ambiguous across rebuilds of the same version; the
full git SHA pins the exact source without relying on prefix uniqueness. A
12-character prefix remains useful for compact visual scanning, while API,
title, and accessibility consumers retain the authoritative identity. Uptime
plus start time together answer "did it just restart?" without forcing the
reader to do clock arithmetic. The `unknown` sentinel is preserved from the
build's own contract so a missing SHA reads as a known-absent value, not a
rendering bug.

---

### REQ-DEPLOY-002A: Report authoritative runtime ownership

THE SYSTEM SHALL expose one typed runtime-ownership snapshot that distinguishes:

- launchd-managed;
- systemd-managed;
- bare-supervisor-managed;
- development;
- unmanaged;
- ambiguous evidence; and
- unsupported platforms.

THE SYSTEM SHALL prove launchd and systemd ownership from the socket-activation
contract used by the running process rather than from the host operating system,
PID 1, or installed service artifacts.

ON Linux without socket activation, WHEN a live owner-only Phoenix supervisor
authenticates as the same user and reports the current process as its verified
direct child under the compatible protocol, THE SYSTEM SHALL report the runtime
as bare-supervisor-managed.

WHEN supported ownership evidence is absent, contradictory, unsafe, unreadable,
or unsupported, THE SYSTEM SHALL preserve the corresponding development,
unmanaged, ambiguous, or unsupported outcome rather than guessing a managed
backend.

THE SYSTEM SHALL keep runtime ownership independent from browser locality and
release-update prerequisites.

---

### REQ-DEPLOY-002AA: Expose optional launch-instance identity

THE SYSTEM SHALL allow `GET /api/deployment` to include one optional typed
launch-instance identifier supplied by the running process environment.

WHEN no launcher supplied such an identifier
THE SYSTEM SHALL encode the field as absent/`null` rather than synthesizing one
from PID, port, start time, or any other heuristic.

WHEN a launcher does supply the identifier
THE SYSTEM SHALL report exactly that value unchanged so a native host can prove
that the responding Phoenix deployment is the exact child process it launched.

---

### REQ-DEPLOY-002B: Present deployment identity and browser access context

THE SYSTEM SHALL present one primary deployment summary containing the running
version and commit, authoritative runtime ownership, and whether the current
browser is viewing Phoenix locally or remotely.

THE SYSTEM SHALL present runtime ownership, browser locality, and action
eligibility as separate facts. A remote browser shall retain read-only
diagnostics while the summary explains that host-local actions are unavailable
from that browser.

THE SYSTEM SHALL describe development and unmanaged runtimes without implying a
deployment failure, while preserving ambiguity and unsupported-platform details
needed for diagnosis.

---

### REQ-DEPLOY-002C: Make diagnostic freshness and refresh scope explicit

THE SYSTEM SHALL identify the freshness and sample time of deployment facts,
resource observations, disk inventory, and release information independently.

WHEN a refresh fails after a successful sample, THE SYSTEM SHALL retain the last
good value and label it stale rather than removing it. WHEN no successful sample
exists, THE SYSTEM SHALL label that diagnostic domain unavailable.

THE SYSTEM SHALL label manual refresh controls by scope. Resource observations
shall continue refreshing only while the page is visible; deployment facts and
disk inventory shall refresh only on their corresponding explicit actions.

---

### REQ-DEPLOY-003: Report network binding and TLS configuration

THE SYSTEM SHALL display the address and port the server is bound to

THE SYSTEM SHALL display whether the listener was provided via socket activation
versus bound directly

THE SYSTEM SHALL display the TLS configuration:

- Whether TLS is enabled
- WHEN TLS is enabled, the mode (`auto` self-signed vs. `manual` provided certs)
- WHEN TLS is enabled, the certificate path, key path, and CA certificate path
  (when present)
- WHEN TLS is enabled in auto mode, the host names the certificate is generated
  for

WHEN TLS is disabled
THE SYSTEM SHALL state plainly that the server is serving plain HTTP

**Rationale:** "How do I reach it and is it encrypted?" needs the bind target and
the TLS posture in one glance. The auto-vs-manual distinction matters because an
auto self-signed cert explains a browser trust warning that a manual cert would
not. Surfacing cert/key paths lets the operator find and inspect the actual
files. Socket activation changes how the process was launched (systemd handed it
the socket), which is worth knowing when the bind address looks surprising.

---

### REQ-DEPLOY-004: Report live managed-resource and host usage

THE SYSTEM SHALL provide a dedicated managed-resource endpoint distinct from the
general deployment snapshot and the disk-sizing endpoint.

THE SYSTEM SHALL expose live CPU, memory, load, and managed-process telemetry only through the dedicated managed-resource endpoint, not through the general deployment snapshot.

THE SYSTEM SHALL display host-wide resource usage including:

- Logical CPU count
- CPU busy/idle state derived from sampled CPU percentages
- CPU busy and idle percentages
- System CPU percentage when available
- Total, available, and used system memory
- Load averages over one, five, and fifteen minutes

THE SYSTEM SHALL display Phoenix-managed resource usage as a separate aggregate
including:

- Current total CPU utilization across attributed managed processes
- Current total memory across attributed managed processes
- Total managed process row count
- Deduplicated managed PID count

THE SYSTEM SHALL attribute managed usage by category, with explicit categories
for:

- API
- Bash
- Browser
- tmux/terminal
- MCP

THE SYSTEM SHALL treat API, Bash, and shell-mode terminal process groups as attributable categories when native process identity is available.

THE SYSTEM SHALL deduplicate shared PIDs before reporting the managed aggregate
so the same native process is not double-counted across categories.

THE SYSTEM SHALL keep Browser, tmux/terminal, and MCP as explicit categories EVEN WHEN some or all native process identity is unavailable, and SHALL report the capability limitation with a reason rather than silently omitting it.

THE SYSTEM SHALL provide per-process rows for every attributed managed PID,
including:

- Process name
- Category
- PID
- CPU percent
- Memory bytes
- Thread count
- CPU time seconds

WHEN a per-process metric cannot be sampled on the host platform or for that
process, THE SYSTEM SHALL report that field as unavailable (`null` on the wire)
rather than a misleading zero.

THE SYSTEM SHALL log per-process metric sampling failures at debug level or above.

THE SYSTEM SHALL measure resource values on both macOS and Linux.

**Rationale:** The operator question is broader than "what is the Phoenix server process using?" The deployment page answers "what resources are Phoenix and the processes it manages using, and how busy is the host around them?" Host memory, idle/busy state, and load make the machine context self-interpreting; category attribution distinguishes assigned managed pressure from explicit attribution capability gaps.
PID deduplication is load-bearing because one native process must not inflate the
managed total simply by appearing in more than one attribution path. Nullable
per-process fields preserve the difference between "zero" and "not observable on
this host or for this process."

---

### REQ-DEPLOY-004A: Poll live resource data while the page is visible

THE SYSTEM SHALL refresh the managed-resource endpoint approximately once per
second while the deployment page is visible.

THE SYSTEM SHALL suspend the initial managed-resource fetch and all periodic polling while the document is hidden.

WHEN the page becomes visible after being hidden
THE SYSTEM SHALL promptly request a fresh managed-resource sample.

THE SYSTEM SHALL avoid overlapping managed-resource requests.

THE SYSTEM SHALL ignore managed-resource completions that arrive after the observing effect has unmounted or been superseded.

**Rationale:** Resource monitoring is useful only when it stays fresh, but
continuous background polling for a hidden tab wastes work and distorts the
operator's mental model of "what I'm actively watching." Roughly one-second
polling keeps the page live without claiming hard real-time semantics, and the
no-overlap rule prevents stacked requests from turning temporary slowness into a
self-inflicted load spike.

---

### REQ-DEPLOY-004B: Maintain bounded rolling history and rollups

THE SYSTEM SHALL maintain a bounded client-side history of recent good
managed-resource samples covering at most five minutes.

THE SYSTEM SHALL derive rolling summaries from that bounded history,
including current, average, and peak values for:

- Managed CPU utilization
- Managed memory usage

THE SYSTEM SHALL present the bounded history as recent-over-time data rather than
as an unbounded historical archive.

**Rationale:** Operators need short-horizon trend context — "is this spike new or
sustained?" — without turning the deployment page into a durable monitoring
system. Five minutes is enough to distinguish a blip from a pattern while keeping
storage bounded and semantics local to the open page.

---

### REQ-DEPLOY-004C: Preserve last-good semantics across refresh failures

WHEN a managed-resource refresh fails after at least one good sample has been
captured
THE SYSTEM SHALL retain the last good sample and bounded history instead of
clearing them.

WHEN the page is showing retained data after a failed refresh
THE SYSTEM SHALL mark that resource display as stale and surface the refresh
error.

WHEN no good sample has been captured yet and a refresh fails
THE SYSTEM SHALL report the failure without fabricating resource data.

**Rationale:** A transient backend or transport failure should not erase the last
known-good picture the operator was using. Marking that picture stale preserves
honesty: the page remains useful while clearly distinguishing retained data from
a newly confirmed sample.

---

### REQ-DEPLOY-004D: Keep deployment facts and live resource monitoring separate

THE SYSTEM SHALL keep the managed-resource endpoint and refresh cycle separate
from the general deployment snapshot and from disk sizing.

THE SYSTEM SHALL allow live resource refresh without requiring build, network,
log, or disk facts to reload.

**Rationale:** Build identity, TLS posture, and on-disk layout are relatively
static compared with live resource data. Splitting the live monitor into its own
endpoint avoids coupling a fast-refresh surface to slower or unrelated data
fetches.

---

### REQ-DEPLOY-005: Report on-disk locations and their sizes

THE SYSTEM SHALL load on-disk locations through a disk-specific API surface so the
page can render build, network, resource, and log facts without waiting for
recursive disk sizing.

THE SYSTEM SHALL display the on-disk locations the deployment uses, each with its
semantic category, absolute path where known, and, where determinable, its current size:

- The SQLite database file
- The data directory root (the parent that holds the database and other state)
- The TLS directory (when TLS is configured)
- The extracted built-in skills directory
- Credential / auth files written by the deployment
- The attachment store: the directory holding file-based attachments when that
  storage mode is active, or an explicit indication that attachments are stored
  inline in the database
- Phoenix-managed git worktrees at their recorded placement, including legacy
  project `.phoenix/worktrees/` paths and externally placed managed workspaces
- Temporary and cache directories used for ephemeral work (e.g. browser caches
  and per-scope browser profiles)

For individually-named files and for directories known to be small, THE SYSTEM
SHALL report a measured size (recursing into small directories).

For directories that may be large or expensive to walk (e.g. browser binary
caches, per-scope browser profiles), THE SYSTEM SHALL report the path WITHOUT a
recursively-computed size, and SHALL indicate that the size was not measured
rather than reporting it as zero.

WHEN a listed path does not exist on disk
THE SYSTEM SHALL show it as absent rather than omitting the row or reporting a
size of zero

THE SYSTEM SHALL give disk sizing its own loading, error, refresh, and sampled-at
state independent of the general deployment facts.

THE SYSTEM SHALL make the Phoenix-managed worktree aggregate expandable into
per-worktree rows sorted by measured size descending, with unmeasured or absent
rows ordered predictably after measured rows.

Managed-worktree and PR-context aggregate paths SHALL describe the known
placement layout. WHEN managed workspaces include placements outside the legacy
project `.phoenix/worktrees/` layout, no placement is known, or the placement inventory cannot be read,
THE SYSTEM SHALL show the aggregate path as unknown rather than extrapolating
the legacy layout.

THE SYSTEM SHALL render managed-worktree row semantics from typed backend
disposition, not by interpreting labels or path strings.

FOR a live/non-terminal managed worktree, THE SYSTEM SHALL show an action to open
the owning conversation and SHALL NOT offer direct deletion from the deployment
page.

FOR a leftover managed worktree, THE SYSTEM SHALL show its disk information
without offering cleanup.

**Rationale:** "Where are my bytes?" is the disk-pressure question. The data
directory is what an operator backs up, copies, or deletes; the caches are what
they clear first when reclaiming space. Sizing the small, owned artifacts is
cheap and useful; recursively walking a multi-gigabyte browser cache on every
page load is neither, so those are shown as paths with an explicit "not
measured" marker. Distinguishing absent from zero-size matters: an absent TLS
directory means TLS was never configured, which is different from a configured
directory that happens to be empty. Managed worktrees are listed because they are
Phoenix-created project checkouts and can dominate disk usage; terminal or
archived conversations do not imply live worktree ownership, but any DB-known
managed worktree path that still exists on disk is still Phoenix-created disk
usage. The attachment store is listed even while attachments live inline in the
database, so the row is a stable home for the file-based attachment directory
once that storage mode is active — the reader always finds attachment storage in
the same place, whether it resolves to a directory or to "inline in the
database."

---

### REQ-DEPLOY-005A: Observe available filesystem space independently

THE SYSTEM SHALL provide an authenticated observation surface for available bytes
on the server filesystems used by its database, data directory, temporary
directory, and configured structured-log and fatal-diagnostic destinations.

THE SYSTEM SHALL sample available-to-process space without querying SQLite or
walking directory contents, deduplicate observations of the same filesystem, and
preserve every represented server-local location. WHEN a destination does not
exist, THE SYSTEM SHALL identify the existing ancestor actually sampled. WHEN a
location or filesystem measurement fails, THE SYSTEM SHALL report that location's
measurement as unavailable with a bounded error category rather than zero bytes.

THE SYSTEM SHALL expose each filesystem's sample time separately from the
response observation time, show its sample age, and provide an independent manual
refresh. WHEN refresh fails, THE SYSTEM SHALL retain the last successful sample
with a stale label, or label the observation unavailable if no sample exists.

WHEN available space is below the displayed warning threshold, THE SYSTEM SHALL
show an observation-only low-space warning. THE SYSTEM SHALL state that available
space provides no write-success guarantee. These observations SHALL NOT control
admission, draining, reopening, cleanup, retries, or readiness.

---

### REQ-DEPLOY-006: Surface logging destinations, never their contents

THE SYSTEM SHALL report every configured structured-log sink and the bounded
latest-fatal destination. Structured logging fans out to independent sinks,
each individually enabled:

- WHEN logs are written to standard output THE SYSTEM SHALL indicate the stdout
  sink is active (captured by the supervising process)
- WHEN logs are written to a process-owned file THE SYSTEM SHALL display that
  file's absolute path
- WHEN a latest-fatal destination is configured THE SYSTEM SHALL display its
  absolute path even though it is written by the pre-logger error and panic hook
- WHEN a sink is not active THE SYSTEM SHALL indicate its absence rather than
  implying output that is not produced

THE SYSTEM SHALL resolve the structured and fatal destinations once per process,
use that immutable resolution for both writing and reporting, and reject aliased
structured and fatal files.

THE SYSTEM SHALL preserve launcher failures that occur before process code can
run in a separate launcher-owned diagnostic, with bounded retention.

THE SYSTEM SHALL NOT render diagnostic or log file contents on the page.

**Rationale:** The page's job is orientation, not log viewing. Showing the path
is a one-step handoff to tools built for tailing and searching; rendering
contents would turn a lightweight diagnostic page into an unbounded data view and
risk leaking sensitive log lines into the browser. The structured sinks are
independent because a deployment may want stdout, a file, or both. The fatal
snapshot is a separate bounded destination because it must work before the
structured subscriber exists. A launcher-owned diagnostic is not reported as a
process-owned sink; it exists only for failures such as loader rejection that
happen before the process can install its hook. The reported destinations are
derived from the same immutable configuration that drives their writers, so the
report and the wiring cannot disagree.

---

### REQ-DEPLOY-006A: Observe persistence-boundary and diagnostic-sink failures

THE SYSTEM SHALL retain bounded process-local failure counts and latest observed
times for required ordinary tool settlement, required startup authority,
disappearing settlement owners, and other local-authority failure boundaries.
These observations SHALL identify bounded boundary categories without claiming
an exact failed SQL statement or storage error provenance unavailable there.

THE SYSTEM SHALL separately observe structured-log and stdout write and flush
errors, fatal-diagnostic write failures, nonblocking structured-log queue drops,
and supported configured trace-export results. THE SYSTEM SHALL distinguish
unconfigured sinks and unavailable exporter observation capabilities from sinks
with no observed failure. THE SYSTEM SHALL NOT imply that no observed failure
proves successful persistence, logging, export, or process health.

Failure observations SHALL require no database or file writes, retain no payloads,
transcripts, secrets, or unbounded error strings, emit no recursive diagnostics,
and introduce no wait before the existing fatal authority close or cutoff.
They SHALL be readable through the authenticated observation surface, survive
failure of diagnostic sinks within that process, and reset on process replacement.
They SHALL NOT own or repair runtime correctness.

---

### REQ-DEPLOY-006B: A panic leaves a bounded backtrace

WHEN a thread panics
THE SYSTEM SHALL write a backtrace to the structured log and, when one is configured, to the latest-fatal destination
AND SHALL record the build version and commit, the executable's load address, its link identity where the platform provides one, and at most 64 innermost return addresses
AND SHALL add function names only when the executable has them, and SHALL say when it does not or when the stack is too deep to name
AND SHALL write what it has before it resolves any name, and the names afterwards
AND SHALL bound the message and the backtrace it writes
AND SHALL call the hook that was installed before it.

The addresses SHALL be collected without allocating in proportion to the stack.

**Rationale:** A panic that is caught leaves the process running, and one that is not leaves nothing else. A panic inside the hook aborts the process, so the hook does as little as it can. Released executables carry no names, and a resolver then answers with a symbol that is not the function, so addresses with what identifies the link are the evidence that can be resolved later.

---

### REQ-DEPLOY-006C: Report that the previous run ended uncleanly

WHEN a server starts
THE SYSTEM SHALL mark itself as running in one private file in its data directory, locked while it runs
AND SHALL empty that mark only when a shutdown has finished, or when a stop signal ends the process before the server waits for one.

WHEN a server starts and finds the mark of a run that is no longer running
THE SYSTEM SHALL, before it changes the mark, log one line and show, with the deployment observations until Phoenix starts after a clean end, the version, commit, process and start time of that run, its last recorded sign of life, whether the host restarted since, and the paths of diagnostics dated between that run's start and this one
AND SHALL tell a run that was asked to stop and ended before its shutdown finished, without failing, from one that nothing asked to stop or that panicked, aborted or exited fatally, and warn only of the second
AND SHALL report an unclean end without those details when the mark cannot be understood.

WHEN a stop signal arrives
THE SYSTEM SHALL record the request in the mark as the signal is delivered, without depending on the async runtime.

THE SYSTEM SHALL treat a stop requested by SIGTERM, SIGINT or SIGHUP that finishes as a clean end, and a process that was killed, aborted, stopped by fatal authority loss, or failed to start as an unclean one. An invocation that does not serve SHALL neither read nor change the mark.

THE SYSTEM SHALL NOT report a server that is still running as ended. An error in reading, locking or writing the mark SHALL NOT change startup, shutdown or exit status.

The contents of diagnostics SHALL NOT be read or shown. No history of runs is kept.

**Rationale:** A service manager restarts a server that died, so its user sees nothing but a brief outage. What can be known afterwards is only what the dead run left behind.

---

### REQ-DEPLOY-007: Freshness of sampled values

THE SYSTEM SHALL identify deployment snapshots, managed-resource samples, and
disk samples as point-in-time measurements.

WHEN the user requests a deployment-facts refresh
THE SYSTEM SHALL re-sample the deployment snapshot without requiring resource or
disk samples to reload.

WHEN the user requests a disk refresh
THE SYSTEM SHALL re-sample disk values without requiring deployment facts or
resource samples to reload.

WHILE the page is visible, THE SYSTEM SHALL refresh managed-resource samples on
their demand-driven cadence independently of either manual refresh action.

**Rationale:** Memory, CPU, and disk sizes drift continuously. A value with no
notion of when it was taken invites the reader to trust a stale number. Sampled
attribution and timestamps keep each surface honest about whether it is a fresh
measurement, retained last-good data, or a separate disk sample taken on its own
cadence.

---

### REQ-DEPLOY-007a: Shared demand-driven resource observations

WHEN one or more deployment, Work Scope, or process-inspector surfaces request live process metrics
THE SYSTEM SHALL derive their overlapping metrics from one timestamped observation generation over a deduplicated set of Phoenix-managed process identities.

WHEN concurrent consumers request metrics within the observation freshness lease
THE SYSTEM SHALL coalesce them onto the same generation rather than repeat native process discovery and CPU measurement.

WHILE no resource consumer requests demand observations
THE SYSTEM SHALL perform no recurring memory or host sampling except for the bounded resource flight recorder defined in REQ-DEPLOY-007b. Owned bash CPU history SHALL follow the resource-aware cadence defined in `../work-scope-load/requirements.md` REQ-WSLOAD-002.

THE SYSTEM SHALL preserve unavailable metrics as unavailable rather than zero, and SHALL protect process attribution against PID reuse by validating native process identity across the sampling interval.

**Rationale:** Demand CPU measurement requires an interval and proportional-memory reads are operating-system work. One shared generation amortizes those reads and gives overlapping surfaces consistent values. Owned bash CPU history uses lightweight cumulative CPU counters independently of demand memory and host collection.

### REQ-DEPLOY-007b: Bounded autonomous resource evidence

THE SYSTEM SHALL attempt nonfatal resource-recorder initialization from the typed runtime data directory before database open, independently of structured-log configuration. Startup SHALL prepare the typed runtime data parent using ordinary directory creation if absent, without changing permissions on existing entries; failure SHALL remain nonfatal for the recorder. The storage leaf SHALL require that parent to exist, belong to the effective user, and prohibit group/other writes. The storage leaf SHALL create only its fixed private child and fixed private segments, rejecting unsafe entries without repair. Initialization or writer failure SHALL NOT change required database startup, authority fencing, fatal exit, or restart ordering.

After application state exists, THE SYSTEM SHALL observe resources through the shared resource-monitor generation no more often than once every 60 seconds, waiting a full cadence after each attempt completes without catch-up bursts. About and the recorder SHALL use the same privacy-safe aggregate projection. The recorder SHALL NOT introduce another native process-tree walk, SQL scan, tracking registry, HTTP request, UI, daemon, or general monitoring framework.

THE SYSTEM SHALL bound recorder storage to two 2 MiB segments, each frame including its header to 1 KiB, and the producer queue to one pending observation in addition to the writer's in-flight observation. Producer admission SHALL NOT wait for disk or queue capacity. Storage I/O failure SHALL stop this process's writer and subsequent sampling without automatic retry.

### REQ-DEPLOY-007c: Fixed privacy-safe observations and honest gaps

THE SYSTEM SHALL persist only typed primitives and fixed enums: process PID and Phoenix startup timestamp, startup/running phase, sample time and process/host uptime, resource-generation and disk-observation times, current API RSS, proportional API and deduplicated managed memory, observed managed PID count, host memory/swap/pressure, available disk bytes by fixed database/data/temporary role, live materialized runtime-handle count, and fixed persistence/logging failure observations.

The recorder SHALL NOT persist database or executable paths, filesystem identities, disk locations, process names, source or conversation identifiers, raw error text, payload strings, secrets, or unbounded collections. Disk-role bytes SHALL reuse the deployment-observations space provider. Host swap SHALL use the shared host sampler's memory refresh. Runtime-handle count SHALL use only a short nonblocking runtime-map read; it SHALL NOT represent queued work, active conversations, or the fatal-authority test owner's count.

THE SYSTEM SHALL distinguish current RSS, Linux proportional set size, macOS physical footprint, and lifetime maximum RSS. Missing metrics SHALL be null, not zero, stale substitutes, or invented peaks. Host pressure, lifetime maximum RSS, and SQLite extended error code SHALL be null without a supported observation at their true boundary. SQLite codes SHALL NOT be inferred from error strings. Resource generation and disk times SHALL identify freshness separately from the final sample time.

Startup records SHALL NOT assert that application state or resources were sampled. Unavailable Phoenix startup, sample, resource-generation, and disk-observation timestamps SHALL serialize as null, not an invented zero. Process identities, wall times, and host/process uptime SHALL provide limited evidence across restarts; absent intervals SHALL remain unknown, with no invented samples, boot identity, gap duration, or lifetime peak. A surviving valid frame SHALL NOT itself prove successful sync before a crash.

### REQ-DEPLOY-007d: Failure deltas and persistence truth

THE SYSTEM SHALL snapshot the existing operational boundary counters and logging failure/queue-drop counters without reading the database. The fixed failure slots SHALL be ordinary settlement, required startup authority, vanished settlement owner, other local authority, structured write/flush, stdout write/flush, fatal diagnostic write, trace export, and structured queue drops. Only positive deltas SHALL be reported; null SHALL mean no reported delta, not proof of zero failures or supported coverage. Final snapshot time and the latest known boundary failure time SHALL remain distinct; queue drops have only snapshot time.

Recorder queue-full, disconnected, encoding, and oversized drops SHALL use four fixed positive-delta slots. Failure and drop baselines SHALL advance only after a successful append and sync; a failed observation SHALL NOT consume its delta. Process-local boundary baselines SHALL restart with the process identity. Sampled, queued, appended, and committed recorder counters SHALL remain distinct in the in-memory diagnostic snapshot; neither queue admission nor observation time SHALL claim persistence. Storage failure diagnostics SHALL use fixed failure codes without paths or raw errors.

### REQ-DEPLOY-007e: Pool and runtime flight record

THE SYSTEM SHALL record, for every checked-out connection of the serving database pool and every acquire that has reached a connection, when it began and a static operation label. Storage SHALL be bounded by the pool size by construction and freed with the connection. Recording SHALL NOT resolve symbols, perform I/O, or wait on anything but short fixed-size critical sections. Work without a label SHALL be reported as unlabeled, and a checkout that could not be recorded as untracked. A connection out of the pool that no owner accounts for, which includes one still being opened, SHALL be reported, approximately, as unlisted. The record SHALL NOT contain SQL text, parameters, row data, message content, conversation identifiers, or filesystem paths.

WHEN the pool probe has waited, or the async runtime has been silent, beyond a fixed threshold
THE SYSTEM SHALL write one record of that episode, at its onset or, if another record was written less than a minute before, as soon as a minute has passed and the episode continues, from an OS thread that needs neither the database nor the async runtime.

THE SYSTEM SHALL log, once a minute from the same thread, one line of fixed pool and runtime fields covering that minute and the connections still held at its end. The watcher's own probe SHALL NOT be counted as work.

WHEN fatal local-authority loss is first signalled
THE SYSTEM SHALL capture the owners before they can release, without waiting and without using the database
AND SHALL write that record from a thread that does nothing else, waiting no longer than two seconds for it before process exit
AND SHALL exit with the fatal status whatever happens while it waits, including a panic.

THE SYSTEM SHALL keep at most eight episode records and eight fatal records, private to the effective user, replacing the oldest of the same kind. Host load, memory, swap, free disk and WAL size SHALL be read only when an episode record is written. Failure to start or to write SHALL NOT change startup, authority fencing, exit status or restart. A coordinated shutdown SHALL release the database as if nothing watched it.

**Rationale:** A process that stops because it could not reach its database leaves no evidence in that database. The record must exist without the resource whose loss it explains, and must not itself be able to delay that resource.

---

### REQ-DEPLOY-008: Keep managed worktree disk inventory read-only

THE SYSTEM SHALL NOT expose an action or endpoint that cleans up a managed
worktree from the deployment disk inventory.
