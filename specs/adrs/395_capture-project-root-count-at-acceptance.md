# ADR-395: Capture Project root count at acceptance

- **Status:** Accepted
- **Date:** 2026-12-24
- **Affects:** `specs/conversation-creation` REQ-CCR-005B

## Context

Project input custody needs to distinguish a Project intent's identifier from an ordinary job's filesystem working directory. Captured roots supply the Project filesystem inputs, but their surviving rows alone cannot prove that a final root was not lost. The mutable named Project and the present filesystem cannot establish the original capture.

## Options considered

- Infer legacy counts from surviving roots: rejected because missing rows cannot be detected.
- Require a count for every capture: rejected because valid historical captures have independent durable evidence but no recorded count.
- Record a count at acceptance for new captures and corroborate legacy captures with durable preparation evidence: selected.

## Decision

Record an immutable positive expected root count with each newly accepted validated capture in the same transaction. Preserve its identity and root records while the job exists, so a same-count substitution cannot disguise a lost input. Validate the count, ordinals and ownership when assembling custody references, and revalidate under the admission writer. Existing captures retain an unknown count; do not backfill from surviving rows. Independent immutable published workspace mappings and guarded durable preparations can corroborate the captures they protect. When a live unknown or incomplete capture still prevents excluding a missing reference, refuse the affected custody admission and retain the existing records and resources. Preserve ordinary job and active scope references.

## Consequences

A live legacy capture without an authoritative count or independent completeness evidence can prevent unrelated cleanup or parent-first destination admission because the missing input's location is unknown. This is an availability cost of preserving custody, not a claim that the legacy capture is empty or corrupt. The decision does not authorize reconstruction, automatic repair, Close changes, cross-version access, or a downgrade guarantee.
