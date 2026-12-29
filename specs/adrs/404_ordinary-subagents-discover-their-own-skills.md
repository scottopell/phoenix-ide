# ADR-404: Ordinary sub-agents discover their own skills

- **Status:** Accepted
- **Date:** 2026-12-28
- **Affects:** REQ-SK-007, REQ-SK-009, REQ-SA-002, REQ-SA-010

## Context

Ordinary Explore and Work children receive repository guidance that can refer to
skills but lack the native reader and catalog. Their assigned cwd may differ
from the parent's. The turn-local metadata snapshot in ADR-142 must not pin
invocation content or override live request permissions.

## Options considered

1. Keep children without skills and require parents to copy instructions. This
   duplicates discovery and can use the wrong cwd.
2. Give ordinary children the existing conversation-audience reader. It uses
   their own cwd and returns instructions as a tool result, without granting any
   other capability.
3. Inherit the parent's catalog or give children Coordinator skills. This
   conflates environments or crosses the Coordinator's trust boundary.

## Decision

Choose option 2. Advertise the ordinary turn snapshot only when the request has
the live native conversation skill capability, including when deferred discovery
can expose it. A terminal-only grace request has no such capability. The ordinary
prompt inspector builds a fresh preview from current files and the full ordinary
tool surface without materializing a runtime. It does not show the active turn
snapshot or grace request. Coordinator research and named Coordinator isolation
are unchanged.

## Consequences

- Children discover the metadata relevant to their cwd and invoke current skill
  sources, including shadowing and deletion, under existing tool admission.
- Skills are instructions, not a grant of write or tool authority. Explore's
  sandbox and Work's inherited authority remain unchanged.
- A grace request drops the catalog from its system prefix and can incur a cache
  miss; retained provider declarations do not imply current callability.

## References

- ADR-142, `specs/skills/requirements.md`, `specs/subagents/requirements.md`
- `SkillTool`, `OrdinaryTurnContext`, `ConversationRuntime`
