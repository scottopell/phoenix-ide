# Prune 12 superseded built-in models, qualify gpt-6.2-sol for parallel Work, type the model helpers

Base: `origin/main` `60b6ff7fb`. Deliverable: a CI-green, review-clean PR against `scottopell/phoenix-ide`. Do not merge, deploy, or release. Do not touch `/home/bits/dev/phoenix-ide`, `~/.phoenix-ide`, or unrelated repos. No Datadog-specific code or URLs committed.

## 1. Catalog prune (`crates/phoenix-llm/src/models.rs::all_models`)

Remove: `claude-opus-4-6`, `claude-opus-4-7`, `claude-opus-4-8`, `claude-sonnet-4-6`, `claude-sonnet-5`, `claude-haiku-4-5`, `gpt-5.6-sol`, `gpt-5.6-luna`, `gpt-5.6-terra`, `gpt-6-astra`, `gpt-6-sol`, `gpt-6.1-sol`.

Keep 13 + mock: `claude-fable-5-2`, `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5`; `google/gemini-4-{neon,hydrogen,carbon,argon}`, `google/gemini-3.8-flash`; `gpt-6.2-astra`, `gpt-6.2-sol`, `gpt-6.1-terra`, `gpt-6-luna`; `mock`.

## 2. Typed model IDs

Today the helpers use string literals that already point at missing models. For example, `pick_default_model` lists `claude-sonnet-4-5`, which is not in the catalog.

- Add a `BuiltinModelId` enum in `phoenix-core`. It goes there because `phoenix-llm`, `phoenix-db` (`SCAN_MODEL`), and `subagent_qualification.rs` all depend on core, and core cannot depend on llm. Give it `as_str()`, `ALL`, and `from_str`. `all_models()` builds each spec's `id` from the enum.
- Add a `RetiredModelId` enum with an exhaustive `replacement() -> BuiltinModelId`. Then `legacy_model_replacement(&str)` parses into `RetiredModelId`, so every target is a live built-in by type. Mappings:
  - `gpt-5.3-codex`, `gpt-5.4`, `gpt-5.5`, `gpt-5.6-sol`, `gpt-6-sol`, `gpt-6.1-sol` → `gpt-6.2-sol`
  - `gpt-5.4-mini`, `gpt-5.6-luna` → `gpt-6-luna`
  - `gpt-5.6-terra` → `gpt-6.1-terra`
  - `gpt-6-astra` → `gpt-6.2-astra`
  - `claude-opus-4-6`, `claude-opus-4-7`, `claude-opus-4-8` → `claude-opus-5-5`
  - `claude-sonnet-4-6`, `claude-sonnet-5` → `claude-sonnet-5-5`
  - `claude-haiku-4-5` → `claude-haiku-5-5`
- Switch these helpers to the enum:
  - `pick_default_model`: `gpt-6.2-sol`, `claude-sonnet-5-5`, `gpt-6.2-astra`, `gpt-6.1-terra`, `gpt-6-luna`, `mock`. This keeps REQ text "prefer exact gpt-6.2-sol".
  - `get_mid_tier_model`: `claude-sonnet-5-5`, `gpt-6.2-sol`
  - `get_cheap_model_with_id`: `claude-haiku-5-5`, `gpt-6-luna`
  - `cheap_model_id_for_provider`: Anthropic → `claude-haiku-5-5`, OpenAIResponses → `gpt-6-luna`. Leave OpenAIChatCompletions (Google) returning the parent and Mock returning `mock`, as the current tests expect.
  - `SCAN_MODEL` (`phoenix-db/src/coordinator_scanner.rs`) and `supports_parallel_work_subagents`
  - Update the doc comments that list preference orders.
- `api/usage.rs::model_pricing` must keep pricing for retired IDs, because historical `turn_usage` rows keep their original model (REQ "preserve original model identity on historical turns"). Key the table on the two enums so neither a live model nor a retired model can lose its price silently.
- Do not edit existing SQLite migrations that mention old IDs.
- Invariant tests:
  - every `BuiltinModelId` (apart from test-only IDs) appears in `all_models()` exactly once, and every `all_models()` ID parses to a `BuiltinModelId`
  - no retired ID appears in `all_models()`
  - every helper preference and replacement target resolves in `all_models()`
  - the replacement table matches the list above exactly

## 3. Parallel Work qualification

- `subagent_qualification.rs`: the allowlist becomes only `gpt-6.2-sol`. Pruning removes the other qualified IDs. Rewrite the tests: `gpt-6.2-sol` qualifies at every effort, and all other built-ins plus retired IDs fail closed.
- **Behavior change for the PR description:** a conversation pinned to `gpt-6-astra` or `gpt-5.6-terra` used to get parallel Work. It now resolves to `gpt-6.2-astra` or `gpt-6.1-terra`, which are unqualified, so it becomes single-Work-writer. This follows from qualification attaching to the resolved model ID. Note it and don't qualify extra models without a probe.
- Check that three things agree for `gpt-6.2-sol` vs. unqualified parents: the effective `spawn_agents` description, the input schema `maxItems`/Work wording in `phoenix-tools/src/subagent.rs`, and runtime batch admission (`runtime/executor.rs`, the three call sites). Add or adjust regressions for each.
- **Live probe** (disposable):
  - Build the branch's `phoenix-ide` binary.
  - Run an isolated server with a temp data dir, temp port, and a temp `[access.aigw]` config. Point `openai_responses` at `https://ai-gateway.us1.ddbuild.io/v1/responses`, set `add_prefix = { openai_responses = "openai/" }`, and get the token from `/opt/dogbrew/bin/ddtool auth token rapid-ai-platform --datacenter us1.ddbuild.io`. Never print the token.
  - Create a parent conversation on `gpt-6.2-sol`. In one `spawn_agents` call it must admit two `mode: "work"` children whose runs overlap in time and which write two separate files.
  - Capture parent and child IDs, start/end timestamps showing overlap, and file paths and contents. Record them in `specs/llm/executive.md`, replacing the "gpt-6.2-sol unqualified" row, and in the PR description.
  - Afterwards, stop the server and delete the temp dir and config.
  - If the gateway, auth, or model rejects the probe, stop and report. That is the one real external blocker.

## 4. Specs, docs, fixtures

- `specs/llm/requirements.md`: update the OpenAI catalog SHALL (line ~57), the Anthropic catalog SHALL, and the legacy-mapping SHALL (~71). Add SHALL NOT clauses for the retired IDs. `specs/llm/responses.allium` too, then `allium check`.
- `specs/llm/executive.md`: add a prune note and the qualification evidence.
- Update stale IDs (about 108 files reference retired IDs) where they are live code or fixtures:
  - Rust tests across `phoenix-ide`, `phoenix-db`, `phoenix-agents`, `phoenix-tools`, and the `anthropic.rs`/`discovery.rs` tests
  - UI fixtures and tests: `ui/src/fixtures/newConversation/scenarios.ts`, `useCreateConversation*.test.ts`, stories
  - `macos/Phoenix/PhoenixTests/ConfigurationTests.swift`
  - `README.md`
- Leave historical artifacts alone: `scripts/qa/**` results, done tasks, ADRs, migrations. Tests that use a retired ID on purpose (legacy resolution, historical pricing) keep it.
- Regenerate codegen if any wire type changes.

## Delivery

- Run `./dev.py check` (full) green.
- Commit in logical splits: typed IDs, prune, qualification, specs.
- Push the branch and open the PR, with the description written per the prs-for-busy-folks skill.
- Watch hosted CI until every required check is green on the final head SHA.
- Run an independent adversarial review (phoenix-adversarial-review) and a Codex review. Fix and re-run until there are 0 actionable findings and 0 unresolved threads.
