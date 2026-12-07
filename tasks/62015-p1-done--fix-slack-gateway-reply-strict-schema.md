# Fix `slack_gateway_reply` strict-schema bug; extend strict-schema catalog test


## Problem

On OpenAI Responses / Codex models (e.g. `codex`), turn 1 of any explicit
Slack-gateway conversation fails immediately:

```
invalid_json_schema: Invalid schema for 'input[0].tools[19].parameters':
Unimplemented keys: ["uniqueItems"]. Compilation limits apply to all strict
schemas in the request.
```

Reproduced on `v0.13.2-rc.38` and still present on `origin/main`.

## Root cause

`crates/phoenix-ide/src/slack_gateway/reply.rs:34` (`Reply::input_schema`)
declares the `request_ids` array property with `"uniqueItems": true`.
OpenAI's Responses API compiles function schemas in strict mode and rejects
`uniqueItems` as an unimplemented keyword, so every turn of a conversation
whose registry includes this tool fails outright on Codex/Responses models.

The keyword is also redundant: `crates/phoenix-db/src/slack_gateway.rs`
(`queue_slack_reply`, around line 627) already rejects duplicate
`request_ids` at runtime via a `HashSet` length check. Removing
`uniqueItems` from the schema loses no real validation.

The tool is wired into an ordinary conversation's registry only when the
product conversation has an explicit Slack-gateway binding
(`crate::slack_gateway::has_explicit_binding`, see
`crates/phoenix-ide/src/runtime.rs` around line 6787-6797), which is why
this only breaks explicit Slack-gateway conversations, not every
conversation.

## Gap in existing coverage

`crates/phoenix-ide/src/coordinator_tools.rs` has
`coordinator_responses_catalog_uses_supported_schema_composition`
(added in PR #1415), which walks Coordinator tool schemas and asserts
absence of `if`/`then`/`else`/`not`/`allOf`/`dependentRequired`/
`dependentSchemas`, plus root `anyOf`/`oneOf`/`enum`/`const`. Two gaps:

1. It only checks the Coordinator tool catalog, never the ordinary
   conversation tool catalog (where `slack_gateway_reply` lives).
2. Its keyword list doesn't include `uniqueItems`, `patternProperties`,
   `propertyNames`, `contains`, `minContains`/`maxContains`,
   `unevaluatedProperties`/`unevaluatedItems`, `minProperties`/
   `maxProperties` — so even if it had run against
   `slack_gateway_reply`'s schema, it would not have caught this bug.

A repo-wide grep confirms `uniqueItems` appears in exactly one tool schema
in the codebase (`slack_gateway/reply.rs`); no other first-party tool
schema currently uses any of the other listed unimplemented keywords. So
this is a single genuine bug plus a test-coverage gap, not a wider
outbreak — but the audit in step 2 below should still be done directly
against the final code, not re-derived from this note.

## Scope of work

1. **Read first**: `AGENTS.md`, the existing strict-schema test in
   `crates/phoenix-ide/src/coordinator_tools.rs`
   (`coordinator_responses_catalog_uses_supported_schema_composition`),
   `crates/phoenix-core/src/domain/strict_tool_schema.rs`, and
   `crates/phoenix-ide/src/slack_gateway/reply.rs`.

2. **Fix the bug**: remove `"uniqueItems": true` from `Reply::input_schema`
   in `crates/phoenix-ide/src/slack_gateway/reply.rs`. Keep the existing
   `minItems: 1` constraint. Do not touch the runtime duplicate-rejection
   logic in `phoenix-db/src/slack_gateway.rs::queue_slack_reply` — it stays
   as the sole enforcement of uniqueness.

3. **Audit all first-party tool schemas** under `phoenix-tools/src/**` and
   `phoenix-ide/src/**` (every `fn input_schema(&self) -> Value` site —
   use `grep -rln "fn input_schema"` to enumerate; this includes ordinary
   tools like `bash`, `patch`, `browser*`, `subagent`, `tmux*`, etc.,
   conditional first-party tools like `slack_gateway_reply` and the
   predecessor/reminder/self-close tools, and the Coordinator tool set) for
   any other OpenAI-strict-mode-unimplemented keyword: `uniqueItems`,
   `patternProperties`, `propertyNames`, `contains`/`minContains`/
   `maxContains`, `unevaluatedProperties`/`unevaluatedItems`,
   `minProperties`/`maxProperties`, `dependentRequired`/`dependentSchemas`,
   `if`/`then`/`else`, root-level `oneOf`/`anyOf`/`allOf`/`enum`/`const`.
   Fix any genuine violation found, preserving the runtime validation it
   backed (duplicate it as a runtime check if it isn't already covered,
   the way `slack_gateway_reply` already is).

4. **Extract a shared strict-schema check helper.** Pull the recursive
   keyword-walk out of `coordinator_responses_catalog_uses_supported_schema_composition`
   into a reusable function (e.g. in `strict_tool_schema.rs` or a shared
   test-support module — pick whichever avoids a test-only dependency
   from non-test code), extend its keyword list to the full set from step
   3, and use it from:
   - A **new** regression test over the ordinary conversation tool
     registry, covering at least: the baseline catalog, a catalog with an
     explicit Slack-gateway binding present (so `slack_gateway_reply` is
     included), and catalogs with browser/subagent tools enabled — pick
     whatever registry-construction entry points already exist for this
     (see how `runtime.rs` assembles a conversation's tool registry) rather
     than re-deriving conversation setup from scratch.
   - The **existing** Coordinator catalog test
     (`coordinator_responses_catalog_uses_supported_schema_composition`),
     keeping its current behavior and coverage intact, just sourced from
     the shared helper.

5. **Add/keep a runtime test** asserting `queue_slack_reply` (or the
   `slack_gateway_reply` tool's `run`) still rejects duplicate
   `request_ids` — this is the behavior that replaces the removed
   `uniqueItems` schema constraint, so a regression here would be a real
   functional loss, not just a schema nicety.

6. **Specs**: check `specs/` for any spec documenting `slack_gateway_reply`'s
   schema or the strict-schema test (e.g. under `specs/slack_gateway/` or
   wherever Slack-gateway tool contracts are documented) and update if the
   schema or test coverage described there is now stale. Follow repo
   conventions in `AGENTS.md` (`requirements.md`/Allium are normative;
   ADRs for decisions; no new `design.md`).

7. **Validate**: run `./dev.py check` to completion (fix any routine
   command/codegen/fixture issues along the way without waiting for
   approval).

8. **Ship for review**: push a clean branch cut from latest `origin/main`
   to `scottopell/phoenix-ide`, open a PR, monitor hosted CI until every
   required check is green on the exact final head SHA, and run
   independent adversarial review plus a Codex review pass, iterating
   until there are 0 actionable findings and 0 unresolved threads.

## Boundaries

- Do not merge, deploy, or release.
- Do not touch `/home/bits/dev/phoenix-ide` (the separate running Phoenix
  installation), `~/.phoenix-ide`, its configs, or unrelated repos.
- Stop and ask only for a genuine external blocker (e.g. missing repo
  permissions, CI infra outage) — handle in-scope command/codegen/fixture/
  rebase/CI/review fixups and rerun without waiting for approval.
