# ADR-355: The wake badge follows reminder acceptance

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** REQ-REM-008, REQ-CONV-007

## Context

The wake badge counted historical reminder rows returned by the bounded list. Ember showed 50 due even though Phoenix had accepted every reminder occurrence. On a phone the badge also took room from the conversation name and run status.

## Options considered

1. Keep a count of elapsed deadlines. The count describes history and depends on the list limit.
2. Persist a separate delivery state on each reminder. This duplicates acceptance evidence from ordinary input admission.
3. Derive the count from ordinary input acceptance and retain deadline history in the reminder list.

## Decision

Derive the due count from the ordinary turn and steering acceptance journals used by reminder delivery. Read the full count alongside the bounded list in one snapshot. Keep past occurrences accessible through the compact status drawer or a wide-layout history icon. On narrow phones, an active wake indicator sits with context usage below Ember's identity and run status.

## Consequences

Accepted occurrences stop contributing to the badge even when their input is queued. A reminder awaiting acceptance continues to appear in the wake count. The list remains bounded and past deadlines remain inspectable.
