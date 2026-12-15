# ADR-378: Qualify the GPT Astra lineage for parallel Work

- **Status:** Accepted
- **Date:** 2026-12-14
- **Affects:** REQ-LLM-003, REQ-SA-001, REQ-PROJ-008, `QualificationIsExplicitAndFailClosed`

## Context

ADR-060 ties parallel Work to individual model IDs, and ADR-365 leaves
GPT-6.2 Sol as the only qualified parent after a catalog prune. This makes
each Astra version a separate approval even though the models share a
lineage. The user directed that “we can qualify by lineage now no need for
exact models (all Astra are capable of multi write agent coordination).”

## Options considered

- Qualify GPT-6.3 Astra individually after the overlap probe. Each future
  Astra would require another policy entry and probe.
- Qualify the built-in Astra lineage after a representative overlap probe.
  Catalog additions inherit the capability from their canonical model identity.

## Decision

Use the lineage rule for Astra. Phoenix qualifies all registered built-in
models with a canonical `gpt-*-astra` ID as parents. GPT-6.2 Sol retains
its individual qualification. A representative live probe verifies the
tool contract, admission, overlapping execution, and distinct writes.

This supersedes the exact-only qualification rule in ADR-060 and the
qualification portion of ADR-365.

## Consequences

- A new built-in Astra can coordinate parallel Work when it enters the
  catalog. At model review, check the advertised guidance and admission.
- The rule assumes a future cataloged Astra preserves this orchestration
  capability. If that assumption fails, revisit the lineage qualification.
- Retired pins take the qualification of the built-in model they resolve to.
  Unknown and operator-defined models use sequential admission. Work
  authority, durable admission, and shared-workspace collaboration rules
  continue to apply under REQ-PROJ-008.

## References

- [ADR-060](060_model-qualified-parallel-work-admission.md)
- [ADR-365](365_prune-superseded-built-ins-and-qualify-gpt-62-sol.md)
- [REQ-PROJ-008](../subagents/requirements.md)
- [Astra qualification evidence](../llm/executive.md)
