# Native `phoenix_ide launchd` restart command (no checkout, Python, or uv)

Move macOS production restart out of `dev.py` + `scripts/launchd_restart_helper.py` and into the shipped `phoenix_ide` binary, so `./dev.py prod restart` and (in a follow-up PR) `Phoenix.app` restart the loaded LaunchAgent the same way. Deliverable: a reviewed PR with passing local checks, passing hosted CI **including a macOS Rust lane**, a clean Codex review and zero unresolved threads. No merge, no deploy.

## Findings that shape the plan

- **No existing hosted lane compiles Rust on macOS.** `macos-app.yml` says "the job compiles no Rust". `ci.yml` has macOS only for release-helper qualification. Linux checks cannot prove macOS health, so this PR adds a macOS Rust lane (see CI below).
- The installed server binary is `~/.phoenix-ide/phoenix-ide`. The pre-PR installed binary has no `launchd` command. After merge, `./dev.py prod restart` must fail clearly ("installed binary predates native restart; run `./dev.py prod deploy`") rather than fall back to the checkout, which REQ-LDD-014 forbids. This is the only behavior change visible to operators.
- Reusable today: `phoenix-core::runtime_env` already resolves the user config as `$XDG_CONFIG_HOME/phoenix-ide/config.toml` or `$HOME/.config/phoenix-ide/config.toml` (`user_config_path_from`, private). `workspace` already has `sha2`, `fs2`, `nix`, `libc`, `uuid`, `chrono`, `tempfile`. `plist` is **not** a dependency yet.
- `dev.py` keeps what the **deploy** side needs from restart state: `_restart_claim_owner` (deploy rejects while a restart marker exists), `_print_launchd_restart_status`, the `LAUNCHD_RESTART_*` paths. The Python deploy helper (`scripts/launchd_deploy_helper.py`) is untouched.

## Design

### New leaf crate `crates/phoenix-launchd`

Keeps the macOS CI lane cheap (small dependency set, no sqlx/axum) and keeps the state machine out of `phoenix-ide`. Deps: `serde`, `serde_json`, `sha2`, `plist`, `fs2`/`nix`, `libc`, `chrono`, `uuid`, `reqwest` (workspace, rustls) for the identity probe. Follows the `foo.rs` + `foo/` layout. Modules:

| Module | Content | Where tests run |
| --- | --- | --- |
| `manifest` | Protocol manifest + validation (same fields as protocol 2; see Versioning) | Linux + macOS |
| `fence` | Shared host-operation fence: `deploy/activate.lock` (non-blocking flock), `deploy/claim.lock` (blocking flock around marker checks), `deploy/active`, `restart/active` (O_EXCL create, fsync file + dir). Same paths and same semantics as `dev.py`. No automatic reclamation | Linux + macOS (tempdir) |
| `launchctl` | `trait Launchctl { print, bootstrap, bootout }`, `trait Signaller { kill }`, a pure parser for `launchctl print` output (state, pid, `properties` keepalive, `path`, `program`, `service name`), and the real macOS impl behind `#[cfg(target_os = "macos")]` | parser: Linux (fixture text copied from the Python tests); real impl: macOS |
| `identity` | `trait IdentityProbe` + reqwest impl. Requires `socket_activated: true`, non-empty version, `git_sha` matching `[0-9a-f]{40}`. `health_insecure_tls` honored only for a loopback host | Linux (local test server) |
| `inspect` | Parse the installed plist (`plist` crate), verify installed state, compute the secret-free summary | Linux (plist fixtures) |
| `restart` | `prepare` (initiator) and `run_helper` (one-shot), both generic over the traits plus a `Clock`; unit/state-machine tests use fakes | Linux + macOS |
| `status` | Atomic durable status writer/reader (temp + fsync + rename + dir fsync, mode 0600) | Linux + macOS |

### CLI surface (in `phoenix_ide`, dispatched in `main.rs`)

The `launchd` dispatch runs **before** the tmux/bash/Chrome shims, diagnostics hook, tokio server and config load, like `--bash-launch-v1`. It must never read `.phoenix-ide.env` or any plist env into process state. `parse_invocation` gets a new `Launchd(args)` variant; the usage string and its tests are updated. All commands print exactly one JSON object on stdout; diagnostics go to stderr. Every output carries `schema_version: 1`. Exit code is 0 for "the requested question was answered" and non-zero only for rejection/failure; the JSON is authoritative in both cases.

1. `phoenix_ide launchd inspect --json` — read-only. Output: `{ok, label, loaded, state, pid, socket_activated, keep_alive, binary_path, plist_path, origin ("http(s)://localhost:PORT"), runtime:{version,git_sha}|null, config_toml:{path, exists}, problems:[…]}`. `config_toml.path` is resolved from the LaunchAgent plist's own `EnvironmentVariables` (`XDG_CONFIG_HOME`, else `HOME`, else the launchd user's passwd home) through the **same** function the server uses (`phoenix-core` gets one new public pure resolver; `PhoenixRuntimeEnvironment::user_config_path` is rewritten on top of it, with a test that both agree). Env values are never emitted — only the derived path and booleans. `socket_activated` is reported from the live `/api/version`. This lets Phoenix.app Managed mode confirm it is attached to the signed-in user's agent and open the exact file.
2. `phoenix_ide launchd restart --json` — prepare + handoff. Success: `{ok:true, state:"prepared", transaction_id, status_path, helper_label, previous_pid, expected:{version,git_sha}}` (helper bootstrapped; process may exit). Failure: `{ok:false, state:"rejected_concurrent"|"precondition_failed", transaction_id, status_path, error:{code, message}}`, where `code` is a stable enum (`concurrent_operation`, `not_installed`, `not_loaded`, `not_socket_activated`, `no_exact_identity`, `artifact_changed`, `handoff_rejected`, …). Never prints prose on stdout.
3. `phoenix_ide launchd status [--transaction ID] --json` — returns the durable restart status for that transaction (or the latest), plus `terminal: bool`, the active restart/deploy claim owners, and the latest deploy status summary when no transaction is given. Reads files only (no launchctl), so the app can poll until `committed` or another terminal state without scraping prose. Unreadable or unmatched status with a live marker is reported as `unresolved`, as `./dev.py prod status` does today.
4. `phoenix_ide launchd restart-helper --manifest PATH --helper-label L --uid N` — internal one-shot entry, invoked only by the helper LaunchAgent. `phoenix_ide launchd --protocol-version` prints the handoff protocol.

Production commands take **no** label/path/port flags. They build a `Target::production()` (label `com.phoenix-ide.server`, `~/.phoenix-ide/…`, `~/Library/LaunchAgents/…`). Tests build a `Target` with disposable values directly, so REQ-LDD-013 is structural: the public CLI cannot be pointed at anything else, and the disposable harness drives `restart-helper` with a hand-built manifest exactly as it drives the Python helper today.

### Handoff and helper behavior (ported 1:1 from the Python)

Prepare: claim under the shared fence → validate plist (label, `ProgramArguments == [binary]`, `KeepAlive`, stream socket listener) → `launchctl print` running with matching plist/program/socket service → `/api/version` has `socket_activated: true` and exact 40-hex SHA → `--build-identity` of the installed binary equals the runtime → `deployed.sha` equals SHA → hash binary/plist/deployed-sha → write immutable 0400 manifest + helper plist whose `ProgramArguments` are `[<installed binary>, "launchd", "restart-helper", …]` → re-check hashes → status `prepared` → `launchctl bootstrap`. Any failure before bootstrap writes `precondition_failed` and releases only its own claim. Prune old transactions (keep 5, never the active owner).

Helper: flock `activate.lock` non-blocking (else `rejected_concurrent`); verify claim ownership, hashes, loaded-job configuration, runtime identity; `SIGHUP` the inspected PID only; poll for a new PID; wait for exact identity; re-inspect (same PID, same config); re-verify hashes; write `committed`. After signaling, failure is `restart_failed` (never rollback language). Release the restart claim on a durable terminal status; bootout the helper job last (detached). Secrets: the manifest, helper plist, logs and status contain no plist env values.

### Versioning

`status.json` fields stay identical, so `dev.py prod status` and old status files keep working. The native manifest uses `manifest_version: 3` and a native-only schema; the helper rejects other versions without conversion (matching how deploy protocol 4 treats older manifests). In-flight protocol-2 transactions are not resumed. Specs say "protocol 2" in a few places; those become the native protocol number.

### `dev.py`

`launchd_prod_restart()` becomes a thin caller: run `~/.phoenix-ide/phoenix-ide launchd restart --json`, print today's human output from the JSON, and map rejection to the existing `ConcurrentLaunchdOperation` / `SystemExit` behavior and messages. Bare-Linux supervisor restart, systemd, and deploy paths are not touched. Delete the Python prepare code that moved (`_installed_launchd_runtime_for_restart`, `_claim_launchd_restart`, `_restart_helper_plist`, `_prune_*`, helper staging). Keep `_launchd_restart_claim_owner`, status printing and constants still used by deploy/status.

### Retiring `scripts/launchd_restart_helper.py`

References found: `dev.py` (staging), `tests/devpy/test_launchd_restart.py` (1088 lines, ~38 tests), `tests/devpy/test_launchd_deploy.py:1186` (stop-window test), `tests/integration/launchd_deploy_harness.py` (`run_restart_scenario`), `.github/workflows/macos-app.yml` path filters, ADR-050. The script is deleted in this PR, after its behavior is covered by Rust tests, the harness is repointed at the binary, and each reference is updated. Python tests are cut down to `dev.py` wiring (JSON → output/exit mapping, no checkout reads, no `.phoenix-ide.env` read, old-binary message).

## Testing

- **Linux (`cargo test`, `cargo clippy`)**: every unit/state-machine test above, via fake `Launchctl`/`Signaller`/`Clock`/`IdentityProbe`: concurrent deploy/restart rejection, no reclamation of stale markers, hash mismatch before/after signal, PID unchanged → timeout → `restart_failed`, identity mismatch, claim release only on terminal status, secret-free manifest (property-style test that plist env values never appear in manifest/helper plist/status/log), 40-hex SHA enforcement, loopback-only TLS-insecure probe, config-path resolution cases (XDG, HOME, relative XDG rejected, empty), and JSON output schema snapshots for all three commands. Port the Python helper's 38 behaviors as a checklist so nothing is dropped.
- **macOS-only**: the real `launchctl print` capture/parse, signal delivery and `bootstrap`/`bootout` code are `#[cfg(target_os = "macos")]`; Linux builds a stub that returns an explicit `Unsupported` error (not silent success). Real-output parsing is covered by the disposable harness.
- **Disposable harness** (`launchd_deploy_harness.py`, REQ-LDD-013 refuse-live checks kept): `run_restart_scenario` runs `phoenix_ide launchd restart-helper` from the **real built binary** against a disposable socket-activated target and still kills the initiator after handoff. Add one scenario that runs the public `launchd restart` path against a disposable `Target`, and one for `inspect`/`status` output.
- `./dev.py check` locally (no host-wide `pkill`, `PHOENIX_CHECK_WORKERS` capped because siblings build here), incl. clippy with workspace lints and `cargo test`.

## CI (macOS is mandatory)

New job in `macos-app.yml` (or `ci.yml` if the path filter model fits better): `macos-15`, `Swatinem/rust-cache`, timeout ≥ 40 min, path-gated on `crates/phoenix-launchd/**`, `crates/phoenix-ide/src/main.rs`, `crates/phoenix-core/src/runtime_env.rs`, `Cargo.toml/lock`, `dev.py`, launchd tests/harness. Steps: `cargo test -p phoenix-launchd --locked`; `cargo clippy -p phoenix-launchd -p phoenix_ide --locked -- -D warnings`; `cargo build -p phoenix_ide --locked`; run the disposable harness with `PHOENIX_IDE_BIN=target/debug/phoenix_ide`. The existing Python restart unittest step stays for the remaining `dev.py` wiring tests. Replace the removed script in the path filters. I will not call the PR green until this macOS job has run on the PR head and passed.

## Docs

Update `specs/launchd-deployment/requirements.md` (REQ-LDD-014/015/016 text: restart runs from the installed executable; add a requirement for the machine-readable CLI contract and read-only inspection), `launchd-deployment.allium` (`RestartTransaction` initiator/protocol), `executive.md` (status, test counts, CI lane), `.agents/skills/phoenix-deployment/LAUNCHD.md`, root `LAUNCHD.md` (the "Installed-runtime restart" section and the old-binary caveat), and a new ADR superseding the helper-location part of ADR-050 (ADR-050 stays as history). Follow `specs/AUTHORING.md` (timeless wording, no task/PR refs) and run its checklist; `allium check` the `.allium`.

## Decisions I'm making unless told otherwise

1. New leaf crate rather than a module in `phoenix-ide` (cheaper macOS lane, clean test seam).
2. No fallback to the checkout Python helper when the installed binary predates the command; clear "deploy first" error.
3. Manifest protocol bumps to 3; `status.json` unchanged.
4. Public CLI has no label/path overrides; test seams are Rust-level `Target` values and the manifest.
5. Adds the `plist` crate (pure Rust, cross-platform) so plist parsing is testable on Linux.

## Out of scope

Phoenix.app changes, deploy helper changes, merging, deploying, Linux/systemd behavior.
