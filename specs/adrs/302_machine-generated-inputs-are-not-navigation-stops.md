# ADR-302: Machine-generated inputs are not navigation stops

- **Status:** Accepted
- **Date:** 2026-11-29
- **Affects:** REQ-CONV-022, REQ-CONV-023, REQ-CONV-023a, REQ-TRACK-005, REQ-GR-014, REQ-BED-020, REQ-SA-001

## Context

The conversation navigation strip lists a chapter for every prompt-like input. Long Coordinator and parent conversations also receive many inputs that no person typed. These include Ember tracking snapshots, sub-agent result summaries, scheduled-reminder deliveries and subscription events. Their chapters crowd the user's own prompts out of the strip, and their full transcript cards interrupt reading. Users navigate by their own prompts and by the objective a conversation was created with, and they skip past these inputs.

REQ-TRACK-005 required compact navigation labels for tracking observations. Subscription events were already excluded from navigation by typed provenance.

Every input carries a server-assigned `InputOrigin`. Its kind can be classified without reading message text. Some kinds are channels rather than authorship evidence. Notably, `internal_conversation` is the origin of the opening objective of a conversation that the Coordinator or another conversation creates through a send. A sub-agent conversation is different: its opening task was stored as `system_generated`, the same kind as the sub-agent results its parent later receives, so provenance alone could not tell a sub-agent's assigned task from machine output.

## Options considered

1. **Keep machine-generated inputs as stops with compact labels.** This is REQ-TRACK-005 as written before this decision. It keeps every input one click away, but the strip still fills with entries the user skips.
2. **Exclude by text pattern**, such as "Sub-agent results" or the tracking preamble. This is cheap, but a user prompt that quotes such text would vanish from navigation. It also breaks silently when producer text changes.
3. **Exclude by typed provenance with an exhaustive classification.** Exclude `system_generated`, `scheduled_reminder` and `subscription_event`. Keep every other kind, including inter-conversation and remote sends. The match has no default branch, so a new kind must be classified before it compiles.
4. **Also exclude inter-conversation sends**, meaning `internal_conversation`, `remote_conversation` and `remote_coordinator`. This makes the strip more aggressively user-only. However, it drops the opening objective of every Coordinator-created conversation from that conversation's navigation.

For sub-agent openings under option 3, two sub-options were considered: recognize the opening positionally (the first input of a registered sub-agent conversation) in the UI, or give it its own origin kind. A positional rule is a second classification path beside provenance and would need the sub-agent registry on every chapter build.

## Decision

Option 3. The provenance kind already exists and is authoritative, so the classification cannot be spoofed by message text. Option 4 was rejected because the opening objective is how a user finds the start of a delegated conversation. Inter-conversation sends are assigned work, not machine noise.

Sub-agent openings get their own origin kind, `sub_agent_task`, written when the parent admits the child. It is navigable and renders as an ordinary prompt. A migration relabels existing openings: the sequence-1 user input of each conversation registered as a sub-agent run, which admission inserts in the same transaction as the run. Direct prompt rendering still gives the model the opening with the system-input prefix it always had, so replayed direct prompts are unchanged. Compaction reference envelopes serialize the typed origin, so a sub-agent opening now appears there as `sub_agent_task` rather than `system_generated`.

Excluded inputs stay in the chronological transcript with exact message anchors. System-generated inputs render collapsed to one muted, expandable line at both view densities. For tracking observations, that line keeps the captured counts and review topic. Scheduled-reminder deliveries and subscription events keep their own presentations.

## Consequences

- **Positive:** The strip shows the user's prompts, assigned objectives and significant assistant prose. A new origin kind cannot silently become a stop or silently disappear. A prompt that quotes system text stays navigable.
- **Negative:** Tracking snapshots and sub-agent results can no longer be reached from the strip. Task-approval handoffs ("Approved plan" inputs that start work in a task worktree) are also `system_generated`, so they leave the strip and collapse too; they were kept that way deliberately rather than given another origin kind. The fork refinement seed is also `system_generated` yet carries the user's typed change request, so it too collapses and leaves the strip; this is a known misclassification tracked separately, not intended behavior. The user must scroll, search or follow a message link. The QA journey's route-reload check for tracking chapters was removed because it depended on those stops.
- **Neutral:** Presentation classes (`inputOriginPresentation`) of existing kinds are unchanged. Remote kinds may still be styled as meta while remaining navigable. REQ-CONV-022's full-density rule now names the collapsed system-input row as its one exception.

## References

- REQ-CONV-023, REQ-CONV-023a (`specs/conversation-ui/requirements.md`); REQ-TRACK-005 (`specs/coordinator-tracking/requirements.md`)
- `isNavigableInput` and `buildConversationChapters` in `ui/src/conversation/conversationChapters.ts`
- `SystemInputMessage` in `ui/src/components/MessageComponents.tsx`
- `ProductCreationOrigin::input_origin`, `persist_sub_agent_results`, `admit_sub_agent_batch_atomically`
- Migration 193 `sub_agent_task_origin` (`run_migration_193` in `crates/phoenix-db/src/migrations.rs`)
