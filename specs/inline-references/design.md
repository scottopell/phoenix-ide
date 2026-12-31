# Inline References - Technical Design

## Architecture Overview

Inline references are trigger patterns the user types in the message input that either (a) expand to inject content before the message reaches the LLM, or (b) complete a path and leave it as literal text for the agent to act on. The two behaviors are structurally distinct and intentionally so. `@` has no expansion meaning (REQ-IR-010, ADR-274):

| Trigger | Behavior | Goes through `MessageExpander`? |
|---|---|---|
| `/skill-name` | Skill instructions injected into LLM message | Yes |
| `./path/to/file` | Path left as literal text; agent reads as needed | No |

For skill references (`/`), a `MessageExpander` layer in `send_chat` resolves them before emitting `Event::UserMessage`, producing `display_text` (stored, shown in history) and `llm_text` (delivered to LLM). For path references (`./`), autocomplete assists the user in typing a correct path, but no server-side transformation occurs at send time.

## Data Model

### REQ-IR-006 Implementation

```rust
struct ExpandedMessage {
    /// Delivered to the LLM (fully resolved)
    llm_text: String,
    /// Stored in DB and shown in conversation history (original shorthand)
    display_text: String,
}
```

`display_text` is what arrives in `send_chat` from the client. `llm_text` is what gets threaded into `Event::UserMessage`. The state machine and DB see only `display_text`; the LLM message-building path uses `llm_text`.

## Expansion Types

### REQ-IR-002 and REQ-IR-003 Implementation: Skill Reference (`/skill-name`)

Syntax: `/skill-name` at the start of the message, optionally followed by additional text.

Resolution:
1. Detect `/` prefix
2. Extract skill name (first token after `/`) and arguments string (remainder)
3. Call `discover_skills(working_dir)` — already implemented in `src/system_prompt.rs`
4. Read the matched skill's `SKILL.md` file content
5. Perform `$ARGUMENTS` substitution (REQ-IR-003):
   - Replace `$ARGUMENTS` with the full arguments string
   - Replace `$ARGUMENTS[N]` / `$N` with individual whitespace-split tokens
   - If no placeholder present but arguments provided: append `ARGUMENTS: <value>`
   - If no arguments provided: load SKILL.md unmodified
6. Result becomes `llm_text`

Skill loading is **always context loading first**. Argument substitution is additive.

## API Contracts

### REQ-IR-004 and REQ-IR-005 Implementation: Autocomplete Endpoints

Autocomplete candidates are a pure function of the working directory the first
message's references expand against. Each discovery endpoint has two forms: a
conversation-scoped form that reads the directory from the conversation record
(`conversation.cwd`), and a directory-scoped form that takes it as the `cwd`
query parameter. The directory-scoped form serves the new-conversation
composer, which has chosen a directory but not yet created a conversation.

**Skill discovery:**
```
GET /api/conversations/:id/skills                         (conversation-scoped)
GET /api/skills?cwd=<dir>                                 (directory-scoped)
Response: { skills: [{ name, description, argument_hint | null, source, path }] }
```
Discovers skills in the working directory. `argument_hint` comes from the
`argument-hint` frontmatter field in `SKILL.md`.

**File search:**
Reuse the existing `GET /api/files/list?path=<dir>` for directory-level browsing. For fuzzy search across the full tree:
```
GET /api/conversations/:id/files/search?q=<query>&limit=<n>                  (conversation-scoped)
GET /api/files/search?cwd=<dir>&q=<query>&limit=<n>                          (directory-scoped)
Response: { items: [{ path, viewer }] }   // viewer: the shared FileViewerKind verdict
```
Both walk the directory with the `ignore` crate (gitignore-aware), cap at
`limit` (default 50), and fuzzy-match on path components with the same scorer.

## Frontend: Inline Autocomplete

### REQ-IR-004 Implementation (shared file picker)

The autocomplete engine lives in the `useInlineReferences` hook. File and
skill suggestions use the working directory. Both the in-conversation composer
(`InputArea`) and the new-conversation composer consume the hook; this is what
makes inline references work in the new-conversation composer before any
conversation exists.

The hook takes `cwd` and calls the directory-scoped endpoints with it. The
skill cache and the in-flight staleness guards key on `cwd`, so switching
directory refetches and a late response for a previous directory is discarded.

The `./`, `/`, and `@` triggers open the same `InlineAutocomplete` component. Trigger detection inspects the text around the cursor on each `onChange`:

- `./` followed by any characters anywhere in the text → open in `path` mode
- `/^<partial>` at start of text → open in `skill` mode (REQ-IR-005)
- `@` at the start of the draft or after whitespace → open in conversation mode (REQ-IR-011), independent of the working directory.

The component is mode-agnostic: it receives the filtered suggestions from the hook, displays them, and calls back with the selected value. On selection:

- `path` mode: inserts `./resolved/path` — plain text, no send-time processing
- `skill` mode: inserts `/skill-name ` with `argument_hint` as ghost text
- Conversation mode: inserts `[escaped title](@conv:<product-conversation-uuid>)` — no send-time processing.

### REQ-IR-008 Implementation (path reference, no expansion)

`./` completion is purely a frontend assist. No backend call is made at send time. The inserted `./path/to/file` string travels to the LLM as-is. The file search endpoint supplies the candidates; nothing happens at send time.

Because there is no expansion, REQ-IR-007 error handling does not apply. The agent receives the path and is responsible for reading it.

## Error Handling

### REQ-IR-007 Implementation

Validation happens in `send_chat` before emitting `Event::UserMessage`. The `MessageExpander::expand()` function returns:

```rust
enum ExpansionResult {
    Ok(ExpandedMessage),
    Err(ExpansionError),
}

enum ExpansionError {
    SkillInvocationFailed { name: String, error: String },
}
```

Errors map to HTTP 422 responses with a structured body the frontend surfaces inline (not a toast — inline error in the input area, blocking send).

## Non-Goals (tracked in Task 571)

`disable-model-invocation`, `user-invocable`, `context: fork`, `agent:` subagent selection, and `!\`command\`` dynamic injection are not covered by this spec.
