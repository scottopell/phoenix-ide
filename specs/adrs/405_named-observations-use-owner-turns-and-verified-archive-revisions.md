# ADR-405: Bind named observations to owner turns and archive revisions

- **Status:** Accepted
- **Date:** 2026-12-28
- **Affects:** REQ-NCO-003, REQ-CEXT-009, REQ-NOBS-001–004

## Context

A named assistant should be able to act on a correction after continuation without treating an earlier assistant suggestion as an owner statement. An archive may change or be temporarily unavailable. An MCP result can supply archive evidence, but it cannot prove which Phoenix owner input committed.

## Options considered

- Retain a model-written summary in the prompt. Easy to start, but a later model cannot distinguish owner corrections from assistant ideas or stale archive text.
- Add a background index with automatic injection. It adds ongoing reads and authorization decisions before there is evidence this is necessary.
- Add bounded, explicit observation tools to one opted-in named product. This keeps the source and owner evidence inspectable and lets the model ask only when needed.

## Decision

Allow one explicitly selected named Coordinator to request a bounded observation store through the normal model tool gate. Phoenix binds a correction to the exact materialized literal owner input and the recorded passage revision. Accept a host-read, current witness from a separately allowlisted reader; never accept caller provenance or a replacement owner statement from model arguments. Use the existing MCP connection and catalog fences with a strict response mode for this read only.

Keep valid older evidence as historical. Revalidate on explicit use, treat confirmed changes as supersession, and return no view on temporary failure. Do not require a distributed archive/database transaction or inject observations automatically. Scope the experiment to one new product and do not change Ember, ordinary work, or existing archive authorization.

## Consequences

A model chooses the reference and interprets the owner's words; enforcement can prove the correction text and its turn, not that choice. Archive freshness is as of the verified source reply. Opt-in rows retain exact source and owner references, so reverting to an older binary requires a paired offline database restore rather than a claim that the older binary protects them.
