# ADR-365: Prune superseded built-in models and qualify GPT-6.2 Sol for parallel Work

- **Status:** Accepted
- **Date:** 2026-12-07
- **Affects:** REQ-LLM-003, REQ-SA-001, REQ-PROJ-008; `QualificationIsExplicitAndFailClosed`

## Context

The built-in catalog carries 25 models. Twelve of them have newer
replacements in the same family: Claude Opus 4.6/4.7/4.8, Sonnet 4.6, Sonnet 5,
Haiku 4.5, GPT-5.6 Sol/Luna/Terra, GPT-6 Astra, GPT-6 Sol and GPT-6.1 Sol.
GPT-6.2 Sol is already the product default.

The parallel Work allowlist (ADR-060, ADR-061) names `gpt-5.6-sol`,
`gpt-5.6-terra`, `gpt-6-astra`, `gpt-6-sol` and `gpt-6.1-sol`, and every one of
them is being pruned. After the prune no built-in parent could run parallel
Work. ADR-060 requires a live probe before a model is qualified: one
`spawn_agents` call must admit two overlapping Work children that write
separate files.

Model IDs in the helpers were plain strings: product default, mid-tier, cheap,
scan, pricing, qualification and legacy replacement. Several already named
models that no longer existed, such as `claude-sonnet-4-5` in the default
preference, and nothing failed when they went stale.

## Options considered

1. **Keep the superseded models and the allowlist** — nothing breaks, but the
   picker keeps showing twelve stale models and qualification stays attached
   to models nobody should pick.
2. **Prune the models and carry qualification over by family**, so that
   `gpt-6-astra` qualifies `gpt-6.2-astra` and so on. This keeps parallel Work
   for migrated pins, but it infers qualification from family and version,
   which ADR-060 rules out.
3. **Prune, map each retired ID to an explicit replacement, and qualify only
   probed GPT-6.2 Sol.** Helper IDs become typed (`BuiltinModelId`,
   `RetiredModelId`), so removing a built-in is a compile error at every place
   that references it.

## Decision

Option 3.

- `all_models()` is built from an exhaustive match over `BuiltinModelId`.
- `RetiredModelId::replacement` returns a `BuiltinModelId`, so every legacy
  replacement target exists by construction.
- The helper preferences, the coordinator scan model, Responses capability
  gates, Anthropic capability gates and usage pricing all reference the enums.
  Pricing is an exhaustive match: a model without a verified price is
  explicitly `None`, never priced at zero by accident.
- Retired models keep their prices because historical turns keep their
  original model ID.
- A configured `DEFAULT_MODEL` that names a retired ID resolves to the
  registered replacement before the generic fallback order applies.
- A user config written before the prune keeps working. `[routing].default_model`
  naming a retired ID uses the replacement. Per-model entries for a retired ID
  (routing overrides, exact include/exclude, name overrides, output caps,
  request-model overrides) are ignored with a warning. They are not moved
  onto the replacement, because a name override or cap written for an old
  model can be wrong for its successor.
- The parallel Work allowlist is exactly `gpt-6.2-sol`. The disposable probe
  passed: one call admitted two Work children that ran for the same 30 seconds
  and wrote `alpha.txt` and `beta.txt`. The evidence is in
  `specs/llm/executive.md`.

## Consequences

- **Positive:** the picker shows only frontier models. Pins to retired models
  resolve to explicit replacements and never fall back to the deployment
  default.
- **Positive:** removing or renaming a built-in can no longer leave a stale
  helper ID behind.
- **Negative:** conversations pinned to `gpt-6-astra` or `gpt-5.6-terra` used
  to get parallel Work. They now resolve to `gpt-6.2-astra` or
  `gpt-6.1-terra`, which are unqualified, so they fall back to a single Work
  writer until those models are probed.
- **Negative:** `gpt-6.2-sol` has no `none` reasoning effort, but
  `gpt-5.6-sol` and `gpt-6-sol` did. A conversation or named worker pinned to
  one of those with an explicit `none` effort now fails at the replacement
  with a request to choose a supported effort or reset it. Phoenix does not
  drop or substitute the override (REQ-LLM-004c).
- **Neutral:** an operator-configured route that reuses a retired ID keeps
  that exact route and its verified Responses request shape (Responses Lite and
  explicit cache markers). Official-route Fast stays limited to the built-in
  GPT-6 models.

## References

- ADR-060: Parallel Work admission is explicitly model-qualified
- ADR-061: GPT-6 Sol is manually qualified for parallel Work
- `BuiltinModelId`, `RetiredModelId::replacement`, `builtin_model_spec`,
  `supports_parallel_work_subagents`, `PARALLEL_WORK_QUALIFIED_MODELS`,
  `DEFAULT_MODEL_PREFERENCE`
- `specs/llm/requirements.md`, `specs/subagents/requirements.md`,
  `specs/subagents/subagents.allium`
