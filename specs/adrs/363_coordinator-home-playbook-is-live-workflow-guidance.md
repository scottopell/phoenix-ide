# ADR-363: Load the Coordinator home playbook as live workflow guidance

- **Status:** Accepted; partially supersedes [ADR-101](101_coordinator-instance-owned-nonproject-home.md) on prompt ingestion
- **Date:** 2026-12-05
- **Affects:** REQ-GR-017, REQ-SK-009, REQ-SK-010

## Context

A path pointer makes the local Coordinator playbook discoverable but relies on the model choosing to read it. The owner asked for the same automatic adoption and context-accounting behavior as ordinary `AGENTS.md`, while retaining the distinct local Coordinator home and saved Authority.

## Options considered

1. **Keep a path pointer only.** Preserves explicit reads but does not reliably apply the playbook to live turns.
2. **Inject a synthetic user message.** Applies the playbook automatically but conflates file content with user direction and puts it on the transcript path.
3. **Add a scoped system-guidance section (chosen).** Uses ordinary turn accounting and refresh boundaries without treating the playbook as Authority or history.

## Decision

Load only a bounded, valid `AGENTS.md` directly under the active instance-owned Coordinator home as explicitly subordinate live system guidance. Capture it at the ordinary first-request and committed refresh boundaries. Keep discovery and quote framing specific to the Coordinator audience; reuse ordinary request construction and accounting. The file is neither a grant nor a compaction or handoff source. Keep the breadcrumb when no guidance can be loaded.

Do not use a synthetic user message, provider-specific admission, an extra count, or a retry without the file. Exact provider fit is not a separate contract for this section.

## Consequences

An edit takes effect at the next admitted turn or executor reconstruction, not on an in-progress model/tool round. An edit can invalidate provider cache reuse and the section can consume room for conversation history. The owner must keep the playbook concise and appropriate for transmission to the selected model provider. Saved Authority and home metadata continue to resolve independently of the snapshot.
