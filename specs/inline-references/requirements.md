# Inline References

## User Story

As a user, I need to embed skill and path references directly in my message so that I can give the AI precise context — either by explicitly loading a skill's instructions (`/skill`) by pointing the AI at a path and letting it decide how much to read (`./path`), or by inserting a link to another conversation (`@`).

## Requirements

### REQ-IR-002: Load Skill Context by Name

WHEN a user sends a message beginning with `/skill-name`
THE SYSTEM SHALL load the named skill's full instructions into the context delivered to the AI

WHEN the named skill does not exist
THE SYSTEM SHALL notify the user before sending and SHALL NOT deliver a broken reference to the AI

**Rationale:** Skills define reusable instruction sets (writing style, review process, deployment steps). Typing `/writing-style` is the explicit, direct way to load that context — rather than relying on the AI to notice the skill is relevant.

---

### REQ-IR-003: Pass Additional Context to Skill Invocations

WHEN a user sends `/skill-name` followed by additional text
THE SYSTEM SHALL make that additional text available within the skill's instructions as substitutable content

WHEN a skill's instructions contain no substitution placeholder and additional text is provided
THE SYSTEM SHALL append the additional text to the skill instructions so the AI still receives it

WHEN no additional text follows `/skill-name`
THE SYSTEM SHALL load the skill's instructions unmodified with no substitution performed

**Rationale:** Skills are context loading by default. Additional text is opt-in enrichment — useful for directing a skill (e.g. `/review src/auth.rs`) without making it a required argument.

---

### REQ-IR-004: Discover Files via Inline Autocomplete

WHEN a user types `./` anywhere in the message input
THE SYSTEM SHALL show an inline autocomplete dropdown of files in the composer's working directory

WHEN the user continues typing after the trigger
THE SYSTEM SHALL filter suggestions by fuzzy match on file path

WHEN the composer is the new-conversation composer, with a directory chosen but no conversation created yet
THE SYSTEM SHALL resolve suggestions against that chosen directory, identically to an in-conversation composer

WHEN the user selects a suggestion
THE SYSTEM SHALL insert the completed `./path/to/file` path at the cursor and dismiss the dropdown

WHEN the user presses Escape
THE SYSTEM SHALL dismiss the dropdown without inserting

**Rationale:** Users don't memorize exact paths. `./` completes the path and leaves it as literal text, so the agent decides how much of the file to read.

---

### REQ-IR-005: Discover Skills via Inline Autocomplete

WHEN a user types `/` at the beginning of the message input
THE SYSTEM SHALL show an inline autocomplete dropdown listing skills available in the composer's working directory

WHEN the user continues typing after `/`
THE SYSTEM SHALL filter suggestions by fuzzy match on skill name

WHEN the composer is the new-conversation composer, with a directory chosen but no conversation created yet
THE SYSTEM SHALL discover skills from that chosen directory, identically to an in-conversation composer

WHEN a skill has an argument hint defined
THE SYSTEM SHALL display it alongside the skill name and description in the dropdown
AND after the user selects the skill, THE SYSTEM SHALL show the hint as ghost text in the input field

WHEN the user selects a suggestion
THE SYSTEM SHALL insert `/skill-name ` at the cursor and dismiss the dropdown

WHEN the user presses Escape
THE SYSTEM SHALL dismiss the dropdown without inserting

**Rationale:** Users may not recall the exact name of a skill. Autocomplete surfaces skill names with their descriptions so the user can recognize the right one. The argument hint communicates that additional context is welcome, without implying it is required.

---

### REQ-IR-006: Preserve Original Shorthand in Conversation History

WHEN a message containing expansion references is sent
THE SYSTEM SHALL store and display the original shorthand the user typed (e.g. `/writing-style`)
AND SHALL deliver the fully expanded content to the AI

**Rationale:** Conversation history should reflect what the user actually did, not a wall of injected skill instructions. The shorthand is human-readable; the expanded form is for the AI.

---

### REQ-IR-007: Graceful Handling of Unresolvable Expansion References

WHEN a message begins with `/skill-name` that matches an available skill
AND the skill's instructions cannot be loaded
THE SYSTEM SHALL present the user with a clear error identifying the skill
AND SHALL NOT send the message until the reference is removed or corrected

WHEN a message begins with `/skill-name` that matches no available skill
THE SYSTEM SHALL treat the `/` as literal text (no error, no block)

**Rationale:** `/` appears in ordinary prose (`use /tmp`), so an unmatched token is literal text rather than an error. A matched skill that cannot load would otherwise reach the AI as a broken reference. `./path` references are not validated at send time (see REQ-IR-008).

---

### REQ-IR-008: Reference Files by Path Without Expansion

WHEN a user types `./` anywhere in a message and completes a path using autocomplete
THE SYSTEM SHALL send the message with the literal path text intact
AND SHALL NOT read or inject the file's contents

WHEN the path typed after `./` does not match any file in the autocomplete results
THE SYSTEM SHALL still allow the message to be sent without error

**Rationale:** Sometimes the user wants to point the AI at a file and let it decide how and how much to read — a full read may be wasteful for a large file, or the agent may only need a specific function. By sending `./src/auth.rs` as literal text, the user delegates the read strategy to the agent. Because no server-side expansion occurs, there is nothing to validate or block on; the agent handles any path resolution itself.

---

### REQ-IR-009: Recover a Late Expansion Rejection Without Replacing New Work

WHEN an expansion error rejects a submission after the composer has cleared it
AND the originating composer is still mounted in the same scope and lifetime
AND its post-clear draft revision is unchanged, with no text, attachments, upload, or independent recording in progress
THE SYSTEM SHALL automatically restore the rejected submission's raw text and attachments for editing
AND SHALL display the expansion error without resending the message.

WHEN automatic restoration is prevented by newer text, attachments, an upload, an independent recording, a changed revision, or a departed composer
AND the originating draft lifetime still exists
THE SYSTEM SHALL leave newer work untouched
AND SHALL retain the rejected raw text, attachments, and error separately for explicit recovery
AND SHALL NOT silently concatenate the rejected submission with the current draft.

THE SYSTEM SHALL bind recovery to the originating conversation's draft lifetime
AND SHALL use revision identity rather than text equality to authorize restoration, including after edits that return the draft to its earlier value
AND SHALL NOT let a late completion mutate another scope or a replacement lifetime after the originating draft is removed.

WHEN the user explicitly restores a retained rejection
THE SYSTEM SHALL require an empty, non-recording composer with no attachments or upload in progress
AND SHALL recheck scope, lifetime, and revision before applying the rejected payload.

This contract concerns expansion rejection only; it does not change transport-failure retry queues or conversation Close behavior. Recovery is in-memory within the originating draft lifetime, not a reload or restart persistence guarantee. Voice text recovery follows [REQ-VOICE-008](../voice-input/requirements.md#req-voice-008-composer-ownership).

---

### REQ-IR-010: Deliver `@` Text Literally

WHEN a message contains `@` text, including an inserted conversation link
THE SYSTEM SHALL preserve it in the message without send-time expansion
AND SHALL NOT read any file, inject any content, or block the message because of it

**Rationale:** Inlining whole files on every turn spends tokens the agent rarely needs; `./path` lets the agent read only what it needs. Autocomplete changes the draft only on explicit selection. Unselected `@` text remains prose, an email address, or code. A completed conversation link does not load the linked conversation into the message.


---

### REQ-IR-011: Link Conversations from the Composer

WHEN a user types `@` at the start of the draft or after whitespace in either the new-conversation or in-conversation composer
THE SYSTEM SHALL offer up to 20 matching suggestions from the 100 most recently updated open conversations in this server's authorized product conversation list, without requiring a working directory.

WHEN the user types a conversation title (including spaces) or a product conversation UUID after `@` or `@conv:`
THE SYSTEM SHALL filter the suggestions by title or UUID and show the UUID so equal titles can be distinguished.

WHEN an `@conv:` query contains slash-led words or other `@` text on the same line
THE SYSTEM SHALL include them in the title query instead of switching to file or skill completion. A new boundary `@conv:` starts a new explicit query. A plain `@` query still yields to `./` file and `/` skill completion.

WHEN the user selects a suggestion with the pointer, Enter, or Tab
THE SYSTEM SHALL replace the active `@` query with a Markdown link whose escaped label is the conversation title and whose destination is `@conv:<product-conversation-uuid>`.

WHEN the user presses Escape
THE SYSTEM SHALL dismiss the suggestions without changing the draft.

WHILE the composer is configured for literal text
THE SYSTEM SHALL NOT offer inline reference autocomplete.

WHEN a draft containing conversation links is submitted without invoking a skill, including to the Global Coordinator
THE SYSTEM SHALL preserve the product references in the model-facing message without expanding them into conversation content. Selecting a suggestion only edits the draft; it does not send a message, create work or a share link, or change access.

**Rationale:** Insert stable links without navigating away. The picker does not search History or peer servers.
