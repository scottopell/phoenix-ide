# Inline References - Executive Summary

## Requirements Summary

Inline references let users embed skill, path, and conversation references directly in their message input. `/writing-style` loads a skill's instruction set into the AI's context, with optional trailing text substituted as `$ARGUMENTS`. `./src/auth.rs` autocompletes the path and sends it as literal text, leaving the AI to decide how and how much to read — no content is injected. `@` searches recent open conversations by title or UUID and inserts a readable Markdown link. All three triggers share an inline dropdown. A matched `/skill` validates at send time and blocks on errors; path references (`./`) do not validate and never block. `@` has no expansion meaning and reaches the AI as typed (REQ-IR-010); file inclusion by `@path` was removed (ADR-274).

## Technical Summary

Skill references route through a `MessageExpander` layer in `send_chat` (and the create-conversation handler, so the first message of a new conversation expands too), producing `display_text` (stored, shown in history) and `llm_text` (delivered to LLM). Skill references call `discover_skills()` from `src/system_prompt.rs` and perform `$ARGUMENTS` substitution. Path references (`./`) bypass the expander entirely — autocomplete is frontend-only. Autocomplete and skill expansion resolve against the same working directory (`ResolutionRoot`): create-time expansion runs against the conversation's `effective_cwd`. Discovery is exposed in conversation-scoped (`GET /api/conversations/:id/{skills,files/search}`) and directory-scoped (`GET /api/skills?cwd=`, `GET /api/files/search?cwd=`) forms, the latter serving the new-conversation composer. Frontend factors the engine into a `useInlineReferences` hook consumed by both `InputArea` and the new-conversation composer. File and skill lookup use the working directory; `@` reuses the authorized product conversation list independently of the directory. The picker searches the latest 100 open conversations and shows at most 20 matches.

## Status Summary

| Requirement | Status | Notes |
|---|---|---|
| **REQ-IR-002:** Load Skill Context by Name | ✅ Complete | `/skill-name` expansion via `discover_skills()` in `message_expander.rs` |
| **REQ-IR-003:** Pass Additional Context to Skill Invocations | ✅ Complete | `$ARGUMENTS` substitution in `message_expander.rs` |
| **REQ-IR-004:** Discover Files via Inline Autocomplete | ✅ Complete | `useInlineReferences` + `InlineAutocomplete.tsx` (`path` mode); `GET /api/conversations/:id/files/search`, `GET /api/files/search?cwd=` |
| **REQ-IR-005:** Discover Skills via Inline Autocomplete | ✅ Complete | `useInlineReferences` + `InlineAutocomplete.tsx` (`skill` mode); `GET /api/conversations/:id/skills`, `GET /api/skills?cwd=` |
| **REQ-IR-006:** Preserve Original Shorthand in Conversation History | ✅ Complete | `display_text`/`llm_text` separation in DB schema, state machine, and handlers |
| **REQ-IR-007:** Graceful Handling of Unresolvable Expansion References | ✅ Complete | `ExpansionError` enum (backend), HTTP 422, `ExpansionError` class in `ui/src/api.ts` |
| **REQ-IR-008:** Reference Files by Path Without Expansion | ✅ Complete | `./` mode inserts literal path only; no server-side expansion |
| **REQ-IR-010:** Deliver `@` Text Literally | ✅ Complete | `message_expander::expand` tokenizes only `/`; `@` suggestions do not cause send-time expansion |
| **REQ-IR-009:** Recover a Late Expansion Rejection Without Replacing New Work | Candidate — hosted verification pending | `InputArea.restoreSubmission` checks composer ownership; `DraftStore.recovery` binds raw payload recovery to draft revision and lifetime. Newer work remains untouched; rejected submissions remain separately recoverable. |
| **REQ-IR-011:** Link Conversations from the Composer | Implemented | Composer tests cover title/UUID lookup, the recent-open limit, duplicate-title selection by UUID, Markdown escaping, literal opt-out, and new drafts without a working directory. |

## Candidate Verification and Scope

The implementation owner reports 83 focused tests plus a draft-lifetime regression passing. Hosted verification is pending; no deployment or production acceptance is claimed. The candidate covers unchanged post-clear restoration, preservation of newer text/attachments/independent recording, separate rejected-payload recovery, and scope/lifetime/revision guards, including edit-away-and-back and removed/recreated draft lifetimes. Voice-specific behavior is defined by REQ-VOICE-008 in `../voice-input/requirements.md`.

This is a bounded late-expansion-error correction, not a generic queue framework. Transport failure/retry queues and Close behavior are unchanged. Recovery remains in memory within the originating draft lifetime. The existing Allium model covers expansion and autocomplete, not composer recovery; REQ-IR-009 is specified in requirements prose without adding a parallel composer state machine.

The asynchronous `addImages` path still uses a captured attachment list and can lose concurrent attachment updates. Dictation now checks draft revision before insertion, including external edits.
