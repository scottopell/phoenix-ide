# Retire Phoenix command suggestion

The owner never adopted Suggest and wants to remove the feature end to end. The simplest steady state is the priority, and a disruptive one-time upgrade is acceptable. [ADR-354](../specs/adrs/354_retire-terminal-command-suggestion.md) records the decision and cutover.

## Observed journey

Phoenix installed `<data_dir>/bin/phx` as a symlink to the server binary and injected its location, API origin, and scoped credential into the terminal environment. The symlink, `phoenix_ide suggest`, and `phoenix-client.py --suggest` all called `POST /api/suggest`. One tool-less model completion supplied command text. Both clients emitted OSC 8 `phxrun:` links, which the web terminal wrote to PTY input upon activation. The feature stored only its scoped credential and password fingerprint.

## Removal scope

- Delete the route, its request and response types, its owner-auth exemption, its entry in the route-auth inventory test, and its credential in `AppState` and fixtures. Remove the stateless LLM helper, dedicated prompt and mock behavior. Keep the shared completion and model selection APIs.
- Delete the Rust suggestion client and the Python `--suggest` command, including its HTTP helper, link encoder, help text and argument validation. Preserve the Python client's normal `--api-url` and externally supplied `PHOENIX_API_URL` behavior. With terminal URL injection removed, a Python client launched in a pane uses its normal discovery unless configured explicitly.
- Delete shim installation and terminal-only `PtyEnvInjection`, including the PATH prefix and suggestion API URL and token. Remove the tmux companion version, refresh path, hint, and associated backend and fake-backend methods. Keep the safe shell environment, launch identity, tmux server-identity token and lifecycle behavior.
- Delete the web terminal's `phxrun:` decoding and write-to-PTY branch along with its non-HTTP protocol opt-in. Preserve ordinary HTTP(S) OSC 8 activation and tmux OSC 8 forwarding for fresh sessions. Verify normal terminal input still uses the existing input path. No native iOS Suggest surface was found.
- Retire the credential in migration 200. Keep migration 198 and its historical behavior, drop the `suggest_capability` table, and verify that older databases with the original `app_settings` keys reach a final schema without either credential representation. Remove Suggest-specific DB accessors and SQL-denial branches. Preserve the other denied credentials and their shared regression coverage.
- Retire the command-suggestion specs and reconcile the live API, auth, terminal, terminal panel, tmux, and federation threat-model documentation and behavioral specs. Preserve ADR-352 as history and record the retirement decision and data disposition. Supersede task 58035, which tracks the old token and refresh behavior.

## Upgrade behavior

Use a one-time operator cutover for the installed artifacts. Before activating the new binary, remove the verified Phoenix-installed `<data_dir>/bin/phx` symlink. A leftover shim can resolve to the new binary, and a no-argument invocation would take the normal server path. Removing `suggest` from the current argument parser makes `phoenix_ide suggest` fail as an unknown command. Preserve other files and user-installed executables.

Accept stale environment values and the old shell wrapper in pre-upgrade tmux servers until those servers are retired. This includes new panes on those same servers. Terminals that need a clean environment can be recreated at an operator-chosen cutover. Preserve normal tmux survival across Phoenix restarts and remove the companion refresh path entirely. Once the route is removed, old tokens cannot request suggestions.

Reload the browser to switch to the new terminal code. An old frontend can turn a scrollback link into the same PTY input frame as typing, so the acceptance check applies to the upgraded frontend. Preserve the terminal input protocol.

Use the existing forward SQLite migration path and verify the intended production deployment route before cutover. Ordinary systemd controllers enforcing REQ-PD-026 refuse a database with pending migrations. If that blocks the target, ship the runtime removal separately and retain the SQL denial until a supported migration removes the table.

## Acceptance evidence

- An owner, an unauthenticated caller, and a caller presenting an old token cannot reach any Suggest handler. The route inventory reflects its absence, and owner, share, federation and OAuth behavior passes existing auth coverage.
- New direct shells and panes on newly started tmux servers receive neither the Suggest shim nor its credential. A tmux server carried across a normal Phoenix restart preserves its running pane and accepts normal input. The cutover removes the installed shim, and the current executable rejects the obsolete `suggest` argument. In the upgraded frontend, HTTP(S) links still work and an old `phxrun:` link produces no PTY write.
- A new database, a pre-198 database with seeded old keys, and a database with migration 198 applied all open with no Suggest credentials. Normal conversation records and the remaining credential protections are preserved.
- `phoenix-client.py --help` no longer lists `--suggest`, and normal CLI behavior and message validation still work. Run the applicable Rust, UI, specs and task validation through `./dev.py check`, plus a terminal smoke test using disposable dev sessions.

## Verification

- Forward migration tests passed with credentials in both the old app settings and the dedicated table. A fresh dev database recorded migration 200 and contained neither credential representation.
- Both obsolete CLI arguments were rejected, and the Python client still listed models. Requests to the retired API matched the unknown-route response with and without a stale token header.
- The fresh browser terminal received no Suggest environment variables. A web hyperlink opened a new tab, a legacy run-link left the prompt untouched, and the same tmux pane retained shell state across a Phoenix restart.
- The workspace Rust suite passed 6,656 tests. The three Chrome lifecycle failures passed on rerun with the required exec shim configured. The existing macOS backtrace test still fails locally because its output gives the short symbol `names` where the assertion expects a qualified `Trace::names` symbol.
