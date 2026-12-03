# ADR-354: Retire terminal command suggestion

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** REQ-CSUG-001–008, REQ-API-013, REQ-AUTH-006, REQ-AUTH-009, REQ-AUTH-011, REQ-TERM-002, REQ-TPANEL-009, REQ-TPANEL-010, REQ-TMUX-015

## Context

Phoenix installs a `phx` shim in its terminals to call a single model completion
through a token-gated HTTP endpoint. The Python client also exposes the
endpoint. Both clients print links that the terminal panel turns into shell
input on click. The owner never adopted this feature and prefers a simpler
system, with a disruptive upgrade acceptable.

The feature writes a scoped token and its associated owner password
fingerprint to the database. Migration 198 moved those values out of general
application settings to restrict agent SQL access. Existing tmux servers can
retain environment values and a shell wrapper across Phoenix restarts. The
wrapper setup does not record its predecessor value.

## Options considered

1. **Hide the helper and retain the runtime.** Existing clients would keep
   working. Phoenix would still carry the endpoint, scoped credential,
   terminal hyperlink input, and companion refresh.
2. **Remove the runtime and clean up every live session during upgrade.**
   Phoenix would need to distinguish its earlier edits from the operator's
   choices and handle multiple clients with different lifetimes. A running
   shell already has its own environment, and a browser running the old
   bundle can still translate a link into an ordinary terminal input frame.
3. **Remove the runtime and use a one-time operator cutover.**
   Old clients and sessions can be replaced on the operator's schedule.
   One forward database migration can remove the unused credential records.

## Decision

Retire REQ-CSUG-001–008, REQ-API-013, REQ-TPANEL-009, and REQ-TMUX-015.
Remove the endpoint, its auth exemption, both CLI entry points, the model
prompt, the PTY environment additions, the tmux companion refresh, and the
link-to-shell input path. Preserve ordinary web hyperlinks under
REQ-TPANEL-010 and ordinary tmux session survival under REQ-TMUX-005.

Retire the token and associated fingerprint under REQ-AUTH-011. Keep
migration 198 in the ledger so an upgrade through it still removes the
original settings keys. Migration 200 drops the dedicated credential table.
Other credential boundaries remain enforced under REQ-AUTH-009.

Before activating a new binary over an existing installation, the operator
removes the verified Phoenix-created symlink at `<data_dir>/bin/phx`. A
no-argument invocation through a leftover symlink could start the server.
The operator reloads browser tabs to replace the terminal client. Tmux
servers from before the upgrade can retain their environment and shell
wrapper until they end. An operator can close those sessions when a clean
environment is needed.

## Consequences

- Phoenix drops an auth exception, a separate credential lifecycle, and the
  ability for terminal hyperlinks to provide shell input.
- An upgrade can require manual shim removal and a browser reload.
- New terminal sessions on new tmux servers get the simplified environment.
  The Python client keeps its normal URL discovery and explicit configuration.

## References

- [ADR-352](352_federation-threat-model-hardening.md) records the earlier
  credential storage decision.
- [Auth requirements](../auth/requirements.md), [terminal panel
  requirements](../terminal-panel/requirements.md), and [tmux
  requirements](../tmux-integration/requirements.md) define the remaining
  contracts.
