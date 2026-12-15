# ADR-379: Restart the launchd production service from a native command of the installed executable

- **Status:** Accepted
- **Date:** 2026-12-14
- **Affects:** REQ-LDD-004, REQ-LDD-014, REQ-LDD-015, REQ-LDD-016, REQ-LDD-036; `RestartTransaction`

## Context

ADR-050 put macOS production restart in `dev.py` plus a checkout-resident Python helper that `dev.py` copied into each restart transaction. Restart therefore needed a repository checkout, a working Python and `uv`. The Phoenix desktop application must restart the signed-in user's LaunchAgent and show the exact `config.toml` its server reads, on machines that have none of those. It also needs to poll restart status without parsing prose.

The contracts of ADR-050 stand: a restart preserves installed artifacts, is owned by an independent one-shot LaunchAgent, shares the deployment host-operation fence, and reports an exact result without claiming rollback.

## Options considered

1. **Keep the Python helper and ship it inside the app** — keeps two implementations and a Python dependency on end-user machines.
2. **Put restart in the desktop application** — ties the restart's lifetime to the application, which can quit while the process is replaced, and duplicates the fence and status logic in Swift.
3. **Add a `launchd` command to the installed `phoenix_ide` executable and run the helper from the same executable** — one implementation in the shipped artifact; the helper is as independent as before because launchd, not the initiator, owns it.

## Decision

Take option 3. A leaf crate, `phoenix-launchd`, holds the handoff, helper state machine, fence, status and inspection logic behind traits for `launchctl`, signals, HTTP, clocks and subprocesses, so its state machines run on any platform and only the real `launchctl` is macOS-specific. The executable dispatches `phoenix_ide launchd …` before any other startup work, so it never loads configuration or starts the server.

The command surface is `restart`, `status` and `inspect`, each printing one JSON document with a schema version and stable error codes, plus an internal `restart-helper` entry that only the helper job invokes. Commands take no label or path argument: they act on the production job, and tests construct other targets in code. `inspect` resolves `config.toml` from the LaunchAgent plist's own environment through the server's resolver, which the executable injects, and reads only the facts it needs from that environment so no value can reach output.

The handoff manifest moves to protocol 3 with a native schema that rejects unknown fields. `status.json` keeps its fields, so deployment-side status display and older status files continue to work. The initiator refuses an installed executable that does not speak the same protocol. `./dev.py prod restart` calls the installed executable and does not fall back to a checkout helper when the executable predates the command: it directs the operator to deploy, because REQ-LDD-014 forbids reading checkout state during restart.

## Consequences

- **Positive:** Restart works with only the installed executable, and the desktop application can start, poll and inspect it without scraping text.
- **Positive:** The state machines are unit-tested on Linux and macOS; macOS CI additionally compiles the executable and restarts a disposable job through real launchd.
- **Negative:** The first restart after upgrading needs a deploy that installs an executable with the command.
- **Negative:** In-flight protocol-2 restart transactions are not resumed by the new helper; they remain diagnostic evidence.
- **Neutral:** The deployment helper, its protocol 4 and the deploy status authority are unchanged.

## References

- ADR-050, whose helper location this supersedes
- `specs/launchd-deployment/requirements.md`
- `specs/launchd-deployment/launchd-deployment.allium`
