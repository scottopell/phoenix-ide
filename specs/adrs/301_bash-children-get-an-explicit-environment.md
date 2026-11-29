# ADR-301: Bash children get an explicit environment, with a named Coordinator credential grant

- **Status:** Proposed
- **Date:** 2026-11-29
- **Affects:** REQ-BASH-019; REQ-BASH-012 (unchanged, cited); REQ-TERM-002 (precedent)

## Context

Work-authority bash (ordinary Work conversations, their sub-agents, and the
Global Coordinator's WorkScope-targeted bash) spawned `bash -c` with the full
Phoenix server process environment. In production that environment is the
launchd plist: `PHOENIX_PASSWORD`, `OPENAI_API_KEY`, the database path, TLS
paths, gateway and telemetry configuration. Terminal and tmux shells already
construct an explicit environment for exactly this reason (REQ-TERM-002), and
Explore bash has its own reduced environment (REQ-BASH-012), so the Work bash
path was the outlier.

Bash output is transcript content: it is persisted in SQLite and sent to the
LLM provider. A read-only scan of the production database found the server
password verbatim in 41 messages across ordinary conversations and
sub-agents, including assistant messages. The OpenAI key did not appear.

The Coordinator's built-in `phoenix-api` skill deliberately relies on
`PHOENIX_PASSWORD` being present in its bash for local API recipes, so removing
the variable everywhere would break a documented Coordinator capability.

## Options considered

1. **Deny-list at the spawn site** — inherit the server environment and remove
   known secret names (`PHOENIX_PASSWORD`, `*_API_KEY`, …). Least disruptive
   for developers whose shells carry toolchain variables. Fails open: every new
   secret the server learns about leaks until someone adds it to the list.
2. **Scrub the server's own process environment at startup** — read secrets
   into configuration, then remove them from the process environment so no
   child of any kind inherits them. Covers MCP stdio servers and git hooks too.
   Requires every secret read to happen before the scrub (LLM configuration is
   built in more than one place) and would also remove the Coordinator's
   documented credential, which would then need re-adding explicitly anyway.
3. **Allow-list at the spawn site, plus a named Coordinator grant** — build the
   child environment from a fixed passthrough list, matching the terminal
   precedent; the Coordinator-targeted spawn mode adds `PHOENIX_PASSWORD` as an
   explicit grant; an operator variable names extra passthrough variables.

## Decision

Option 3. It fails closed: a new server secret does not reach bash unless
someone adds it to a list whose purpose is "safe to pass". It matches the
existing terminal and Explore constructions, so all three bash-like surfaces
now share one rule. The Coordinator credential becomes a property of the spawn
mode (`BashSpawnMode::credential_grant`) rather than an accident of
inheritance, which keeps the skill contract working while making it visible.

The passthrough list includes toolchain, proxy and CA-bundle variables because
those break silently and are not secrets in normal use.
`PHOENIX_BASH_ENV_PASSTHROUGH` covers the rest without a code change.

## Consequences

- **Positive:** ordinary agents and sub-agents can no longer read server
  secrets or server configuration from their environment; an agent running
  `env` no longer copies them into the transcript. Agent bash no longer sees
  `PHOENIX_DB_PATH` and similar configuration, which could steer a nested
  `./dev.py` toward production paths.
- **Negative:** developers running Phoenix from an interactive shell lose
  ambient variables agents may have relied on (language version managers,
  custom tool homes); they must name them in `PHOENIX_BASH_ENV_PASSTHROUGH`.
  The Coordinator still holds the full server password rather than a scoped,
  revocable token. This boundary is defense in depth, not isolation: Work bash
  is unsandboxed and runs as the server user, so it can still read files such
  as the launchd plist.
- **Neutral:** MCP stdio servers still inherit the server environment; that is
  a separate surface with its own compatibility trade-off. Secrets already
  written into transcripts are unaffected and need credential rotation.

## References

- REQ-BASH-019, REQ-BASH-012 (`specs/bash/requirements.md`)
- REQ-TERM-002 (`specs/terminal/requirements.md`), `phoenix_terminal::spawn::build_env`
- `bash::child_env::bash_child_env`, `BashSpawnMode::credential_grant`
- Coordinator skill `phoenix-api` (`crates/phoenix-skills/src/builtin/phoenix-api/`)
