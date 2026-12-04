# Add `google/gemini-3.8-flash` as a built-in model, through a CI-green PR

Datadog AI Gateway now serves `google/gemini-3.8-flash` (`openai_chat_completions`
backend, 1,048,576 context window, 65,536 max output tokens) alongside the
existing built-in Gemini 4 family (`google/gemini-4-neon`, `-hydrogen`,
`-carbon`, `-argon`). Add it as a first-class built-in model and land a
CI-green, review-clean PR against `scottopell/phoenix-ide`. Do not merge,
deploy, or touch `/home/bits/dev/phoenix-ide` (the running install).

## Read first

- `AGENTS.md` (repo root) — model-addition review policy (`subagent_qualification.rs`
  qualification review), commit/push authorization, `./dev.py check` usage.
- `specs/llm/requirements.md`, `specs/llm/executive.md`,
  `specs/llm/chat-completions.allium`, `specs/llm/llm.allium` — Gemini Chat
  Completions replay/thought-signature/tool-image/effort contracts.
- `specs/adrs/276_preserve-gemini-tool-signatures-through-chat-completions.md`.

## Why this is more than "add a catalog entry"

The four existing Gemini 4 models are **not** matched by family/prefix
everywhere — several code paths use an exact, closed `matches!(id, "a" | "b" |
"c" | "d")` allowlist on purpose (see
`gemini_tool_image_support_does_not_follow_family_or_request_spelling` in
`openai.rs`, which asserts family-based inference is wrong). Each such list is
a separate place that needs the fifth ID added. Grep `gemini-4` and
`gemini_4` across `crates/` before concluding you've found them all; known
sites as of `3ed8a86b8` are listed below, but treat this as a checklist to
verify, not a ceiling.

## Code changes

1. **`crates/phoenix-llm/src/models.rs`** — add a `ModelSpec` for
   `google/gemini-3.8-flash`: `backend: ModelBackend::OpenAIChatCompletions`,
   `family: "Google"`, `context_window: 1_048_576`, `max_output_tokens: 65_536`,
   `recommended: true`, `supports_tool_search: false`,
   `source: ModelSource::BuiltIn`, `service_tier_capabilities: Unsupported`.
   For `effort_capabilities`, match the sibling models'
   `EffortCapabilities::supported_unknown(&[Low, Medium, High])` **unless**
   you find documented evidence gemini-3.8-flash's accepted native effort
   values or default differ — if undocumented, keep `NativeDefault::Unknown`
   per the repo's REQ-LLM-003b policy (don't invent a known native default).

2. **`crates/phoenix-llm/src/openai.rs`** — add `"google/gemini-3.8-flash"` to
   the `ChatRoute::for_model` exact-ID `matches!` (~line 3705, alongside the
   other four), so thought-signature replay, Gemini-gateway/direct routing,
   reasoning/effort translation, finish-reason handling, and tool-result image
   delivery (REQ-LLM-004 gateway-vs-direct image placement) all cover it.
   Update every test that currently hardcodes "4 Google models" or the
   4-element Gemini arrays, e.g. `gemini_chat_preserves_tool_result_images_in_place`
   (`assert_eq!(models.len(), 4)` → 5) and the other `gemini_*` tests around
   lines 5080–5230 and 9130–9280 — add gemini-3.8-flash-specific assertions
   where it strengthens coverage (don't just bump a count).

3. **Qualification/allowlist sites — add the ID, do NOT qualify it for
   parallel Work** (conservative single-Work-writer-parent default per
   AGENTS.md "Model addition review" and REQ-LLM-003's
   "SHALL NOT use catalog family or version ordering to infer orchestration
   qualification for an unlisted model"):
   - `crates/phoenix-core/src/subagent_qualification.rs` — add
     `"google/gemini-3.8-flash"` to the `exact_allowlist_fails_closed` test's
     unqualified list (it must stay absent from `supports_parallel_work_subagents`'s
     `matches!`).
   - `crates/phoenix-tools/src/subagent.rs` — add it to the unqualified list in
     `schema_guidance_uses_exact_parent_qualification`.
   - `crates/phoenix-ide/src/runtime/executor.rs` (~line 31692) — add it to
     `unqualified_builtin_parent_models_remain_sequential`'s parent-model list.
   - Per AGENTS.md's "Model addition review" section, explicitly record in the
     PR that gemini-3.8-flash stays an unqualified single-Work-writer parent
     (no disposable parallel-Work probe is needed/expected for this addition).

4. **Regression tests to add/extend** (don't just satisfy existing asserts):
   - `crates/phoenix-llm/src/models.rs` — catalog shape test coverage for the
     new entry (context window, max output, effort capabilities).
   - `crates/phoenix-llm/src/registry.rs` —
     `gemini_builtins_require_a_configured_gateway_and_keep_google_identity`:
     add `"google/gemini-3.8-flash"` to its model list.
   - `crates/phoenix-llm/tests/gemini_gateway.rs` — add to `GEMINI_MODELS`
     (bump `[&str; 4]` → `[&str; 5]`). This test is `#[ignore]`-gated (live
     gateway credentials); see verification step below.
   - `crates/phoenix-llm/tests/shared_tool_search.rs` — add to its Gemini
     model array; confirm `supports_tool_search: false` still holds for the
     new model (tool-search is a per-model-capability flag, not auto-derived).
   - `crates/phoenix-llm/tests/user_model_config.rs` — spot-check it isn't
     affected (it pins gemini-4-neon specifically as a config-precedence
     fixture; no change expected, just confirm).

5. **Pricing/UI**: confirmed no static per-model pricing table or UI-side
   hardcoded model list exists (cost calc is usage-based, not a price table;
   UI gets its model list from the backend catalog). No changes expected
   there — but re-check at implementation time in case this has changed.

## Specs

- **`specs/llm/requirements.md`** REQ-LLM-003: the line
  `THE built-in Google gateway catalog SHALL include \`google/gemini-4-neon\`, ...,
  and \`google/gemini-4-argon\`` must gain `google/gemini-3.8-flash`.
- **`specs/llm/executive.md`**: add a `| \`google/gemini-3.8-flash\` | Single Work
  writer; parallel Work unqualified |` row to the qualification table
  (~line 34), consistent with the other four Gemini rows.
- **`specs/llm/chat-completions.allium`** / **`llm.allium`**: update any
  enumerated Gemini model lists for consistency; keep naming/timeless-ness
  conventions from `AGENTS.md`'s Specifications section (no task/PR refs, no
  "currently"/status language in `requirements.md`/`.allium`).
- No new ADR expected unless you discover gemini-3.8-flash needs a genuinely
  different behavior (e.g. a different thought-signature or effort contract
  than the Gemini 4 family) — if so, write one per `specs/adrs/README.md`
  conventions and cross-reference ADR-276.

## Verification (be honest about what's actually run)

- Local: `./dev.py check` green (fix any in-scope clippy/fmt/test/codegen/task
  issues it surfaces; rerun until clean).
- `cargo test` across `phoenix-llm`, `phoenix-core`, `phoenix-tools`,
  `phoenix-ide` for the touched modules/tests named above.
- Live/wire verification: `gemini_gateway.rs`'s tests are `#[ignore]`-gated
  because they hit the configured gateway and incur small inference charges.
  If (and only if) this environment has a working gateway credential helper
  configured (check how the existing ignored test resolves
  `openai_chat_completions_base_url`/credentials — see e.g. the probe
  described in `tasks/41019-p2-ready--drive-turn-waits-for-requested-turn-comp.md`
  for the pattern used for prior Gemini models), run the ignored test(s) for
  `google/gemini-3.8-flash` specifically and report exact pass/fail, latency,
  and what was and wasn't exercised (streaming vs non-streaming, tool-call
  round, thought-signature replay). If no credentials are available, say so
  plainly in the PR description — do not claim live verification that wasn't
  performed. Never print secrets.

## Git / PR workflow

- Branch from `origin/main` at `3ed8a86b8` (or current tip — fast-forward
  first and note the actual base SHA used).
- Commit in logical units (catalog+routing, qualification allowlists+tests,
  specs) using the repo's conventional-commit-ish prefixes.
- Push the branch, open the PR against `scottopell/phoenix-ide` (default gh
  account per AGENTS.md `<github>` routing — this is not a `ddoghq/*` repo).
- Monitor hosted CI (`gh pr checks --watch` or equivalent) until every
  required check is green on the **exact final head SHA**. Fix and push
  follow-ups for any in-scope failures (lint, fmt, test, codegen-stale guard,
  task-filename validation) without waiting for approval.
- Run an adversarial/independent review on the exact head (the
  `phoenix-adversarial-review` skill is built for this) and on any PR/Codex
  review comments that land; address valid findings, push follow-up commits,
  and re-verify CI is green again after each.
- Stop and report back only for a genuine external blocker (e.g. gateway
  credentials unavailable for live verification, GitHub auth/SAML issue,
  CI infra outage) — do not merge, deploy, or release, and do not touch
  `/home/bits/dev/phoenix-ide` or unrelated repos.

## Done means

- `google/gemini-3.8-flash` behaves identically to the Gemini 4 family across
  every code path that currently special-cases those four IDs, confirmed by
  grepping for remaining `gemini-4`/`gemini_4` literals with no unexplained
  gaps.
- It is explicitly unqualified for parallel Work (fails closed), matching the
  other four Gemini models.
- `specs/llm/requirements.md` and `executive.md` reflect the new model.
- PR is open, CI is green on the final head SHA, and review feedback
  (automated + requested adversarial pass) has been addressed.
