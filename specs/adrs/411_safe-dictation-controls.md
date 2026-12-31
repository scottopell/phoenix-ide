# ADR-411: Make recording one action and discarding a deliberate decision

- **Status:** Accepted; supersedes the Escape behavior in ADR-408
- **Date:** 2026-12-30
- **Affects:** REQ-VOICE-001–008, REQ-VOICE-011, REQ-VOICE-013, REQ-IOS-032

## Context

Recording is frequent, changing the destination is occasional and a lost take can be irreplaceable. A generic Stop button does not say whether it will send a message. Cancel can be mistaken for a safe way to stop, particularly when the draft and recording share a composer.

## Options considered

- Always open the picker first. This slows repeated recording even when the user has already chosen a model.
- Use one mic action with a remembered destination, and a separate control for settings and saved audio. Give the safe path a descriptive primary action; interrupt capture before any destructive prompt.

## Decision

Choose the second option. Use a single available buffered route on first use only after discovery completes. If the saved route disappears, never substitute another model. Keep live browser speech an explicitly labeled exception with no retained recording.

Use **Stop & transcribe** for final editable text, **Pause** to interrupt capture and **Discard** for destructive action. Escape keeps recoverable audio. A confirmation focuses the non-destructive choice; nothing records while a prompt is open. Show the destination quietly, reserve space for the clock, and keep draft text and attachments in context.

## Consequences

An empty editor yields its space to recording. A populated editor stays available for edits, requiring revision checks before any delayed result can be inserted. Interrupted takes use local recovery space until explicitly discarded or inserted. Confirmation is required for destructive decisions, not for ordinary use of an available buffered destination.
