# Prose Feedback UI

## User Story

As a user reviewing text files (markdown documentation, source code, or plain text), I need to browse files in the conversation's working context, open them for review, annotate specific lines with notes, and send those notes as a bundled message to the AI agent, so that I can provide structured feedback without manually copying line numbers and content.

## Requirements

### REQ-PF-001: Browse Conversation-Scoped Files

> **Note:** File browsing UI is defined in `specs/file-explorer/`. This requirement describes the core browsing behavior; REQ-FE-001 and REQ-FE-010 define the desktop panel and mobile overlay hosts respectively.

WHEN user triggers file browsing
THE SYSTEM SHALL display the file tree rooted at the conversation's working directory
AND show the current working directory path
AND list all files and directories in the current directory
AND indicate file types with icons (folder, text, code, markdown)

WHEN user taps a directory
THE SYSTEM SHALL navigate into that directory
AND update the current path display
AND show the new directory contents

WHEN user taps the back/up button
THE SYSTEM SHALL navigate to the parent directory
AND update the listing

WHEN user taps a text file (any extension)
THE SYSTEM SHALL open the prose reader for that file

**Rationale:** Users need to navigate the conversation's working-directory structure to find files they want to review. Visual indicators help identify file types quickly.

---

### REQ-PF-002: File Listing Display

WHEN displaying directory contents
THE SYSTEM SHALL show folders first, then files
AND sort each group alphabetically (case-insensitive)
AND display file/folder names with appropriate icons
AND show file sizes for files (human readable: KiB, MiB, GiB)
AND show modification time (relative: "2 hours ago", "3 days ago")
AND show all files including non-viewable files (binaries, etc.)
AND disable non-viewable files with visual indication (grayed out)
AND show tooltip or subtitle "Non-viewable file" for disabled items

WHEN directory contains more than 100 items
THE SYSTEM SHALL virtualize the list for performance

WHEN directory is empty
THE SYSTEM SHALL show "Empty directory" message

**Rationale:** Consistent ordering and metadata helps users find files efficiently. Showing all files (even non-viewable ones) gives complete directory context. Virtualization prevents performance issues in large directories.

---

### REQ-PF-003: File Browser Navigation

WHEN file browser is open
THE SYSTEM SHALL show a header with:
  - Current directory path (truncated if needed with ellipsis)
  - Up/back button (disabled at root)
  - Close button to return to conversation

WHEN path is too long for display
THE SYSTEM SHALL show "..." at the beginning
AND preserve the last 2-3 path segments visible

WHEN user is at the working-directory root
THE SYSTEM SHALL disable the up button

WHEN user expands or collapses a directory
THE SYSTEM SHALL persist this state for the current conversation
AND restore expanded/collapsed states when file browser is reopened
AND maintain separate expansion states per conversation

WHEN conversation ends or user switches conversations
THE SYSTEM SHALL reset all expanded/collapsed states

**Rationale:** Clear navigation context prevents users from getting lost in the directory structure. Persisting folder expansion state within a conversation reduces repetitive navigation actions when reviewing multiple files.

---

### REQ-PF-004: File Type Detection

WHEN displaying files
THE SYSTEM SHALL detect file types by extension:
  - Markdown: .md, .markdown → [icon: document-text]
  - Code: .rs, .ts, .tsx, .js, .jsx, .py, .go, .java, .cpp, .c, .h → [icon: code]
  - Config: .json, .yaml, .yml, .toml, .ini, .env → [icon: settings]
  - Text: .txt, .log → [icon: document]
  - Image: .png, .jpg, .jpeg, .gif, .svg, .webp → [icon: image]
  - Data: .db, .sqlite, .bin, .dat → [icon: database]
  - Other/unknown → [icon: file]
  - Directories → [icon: folder]

WHEN file has no extension
THE SYSTEM SHALL use backend-provided type information
AND backend MAY check shebang for scripts (e.g., `#!/usr/bin/env python`)
AND backend SHALL NOT peek at file contents in large directories

WHEN file is non-viewable (binaries, data files)
THE SYSTEM SHALL show with appropriate icon but in disabled/grayed state
AND NOT allow selection

WHEN file is viewer-openable (text or image)
THE SYSTEM SHALL allow selection
AND open it in the viewer — text in the prose reader, images in the image preview

**Rationale:** Visual file type indicators help users quickly identify relevant files to review. Minimalistic icons maintain a clean, professional interface. Images are openable in the viewer, so only genuinely non-viewable binaries are disabled — and that openability is one server-side classification shared by every entry point (sidebar, quick-open, linkified paths), never re-derived per surface. Showing but disabling non-viewable files provides complete directory context without confusion. Backend-side type detection prevents frontend performance issues when browsing large directories.

---

### REQ-PF-005: Open File for Review

> **Note:** File selection triggers are defined in `specs/file-explorer/` (REQ-FE-003). This requirement describes prose reader behavior once a file is selected.

WHEN user selects a text file
THE SYSTEM SHALL display the file content in a full-screen reading overlay
AND show the filename in a header bar
AND provide a back/close button to return to the conversation

WHEN file is markdown format (.md, .markdown)
THE SYSTEM SHALL render the content with formatted headings, lists, code blocks, and emphasis

WHEN file is source code (recognized extensions: .rs, .ts, .tsx, .js, .jsx, .py, .go, .json, .yaml, .yml, .toml, .css, .html)
THE SYSTEM SHALL display with syntax highlighting and line numbers

WHEN file is plain text or unrecognized format
THE SYSTEM SHALL request file content from backend
AND backend SHALL validate text encoding during read
AND display as monospace text with line numbers if valid encoding
AND show error message if backend reports invalid/binary data

**Rationale:** Users need to read files in a comfortable format before providing feedback. Rendering markdown and highlighting code improves readability. Text encoding validation happens during file read (not listing) for performance.

---

### REQ-PF-006: Select Content for Annotation

WHEN user long-presses (500ms) on a line or paragraph
THE SYSTEM SHALL trigger haptic feedback (if device supports vibration)
AND display an annotation dialog anchored to that content
AND show the line number and a preview of the selected content (first 100 characters)

WHEN user releases before 500ms threshold
THE SYSTEM SHALL NOT open the annotation dialog (treated as normal touch/scroll)

WHEN user moves finger during long-press
THE SYSTEM SHALL cancel the long-press gesture immediately
AND allow normal scrolling to continue
AND require movement threshold of only 10 pixels to trigger cancellation

**Rationale:** Long-press is a familiar mobile gesture for contextual actions. The 500ms threshold and aggressive movement cancellation (10px threshold) prevents accidental triggers while scrolling, especially during slow reading scrolls. Users who slowly scroll while reading should never accidentally trigger annotations.

---

### REQ-PF-007: Add Annotation Note

WHEN annotation dialog is open
THE SYSTEM SHALL display a text input for the user's note
AND auto-focus the text input
AND show Cancel and Add Note buttons

WHEN user taps Add Note with non-empty text
THE SYSTEM SHALL create a note associated with the selected line
AND close the annotation dialog
AND clear the note input

WHEN user taps Add Note with empty text
THE SYSTEM SHALL NOT create a note (button should be disabled)

WHEN user taps Cancel or taps outside the dialog
THE SYSTEM SHALL close the annotation dialog without creating a note

WHEN user presses Escape key
THE SYSTEM SHALL close the annotation dialog

WHEN user presses Ctrl+Enter or Cmd+Enter
THE SYSTEM SHALL submit the note (same as tapping Add Note)

**Rationale:** Standard dialog interactions with keyboard shortcuts for power users.

---

### REQ-PF-008: View and Manage Notes

WHEN one or more notes exist
THE SYSTEM SHALL display a badge in the header showing the note count
AND display a Send button in the header

WHEN user taps the note count badge
THE SYSTEM SHALL open a notes panel (bottom drawer on mobile)
AND list all notes showing: line number, content preview (60 chars), and note text
AND provide a delete button for each note
AND provide Clear All and Send All action buttons

WHEN user taps a note's line number in the notes panel
THE SYSTEM SHALL close the notes panel
AND scroll the content view to that line
AND briefly highlight the line (2 second animation)

WHEN user taps delete on a note
THE SYSTEM SHALL remove that note from the list

WHEN user taps Clear All
THE SYSTEM SHALL remove all notes
AND close the notes panel

**Rationale:** Users need to review their notes before sending, correct mistakes, and navigate back to annotated lines.

---

### REQ-PF-009: Send Notes to Conversation

WHEN user taps Send (header) or Send All (notes panel)
THE SYSTEM SHALL format all notes as a structured message:
  - Notes grouped under a heading naming each file
  - For each note: its line number and the quoted raw line content, followed by the note text
  - The quoted line content SHALL be the exact text from the file, cut to at most 200 UTF-16 code units with an ellipsis marking a cut, so it stays greppable without unbounded size
  - A cut SHALL NOT split a character: the quoted text SHALL contain no lone surrogate
  - Notes separated by blank lines
AND inject the formatted text into the message input field
AND clear all notes
AND close the prose reader overlay

WHEN formatted notes are injected into message input
THE SYSTEM SHALL append to any existing draft text (with blank line separator if draft is non-empty)
AND focus the message input

**Rationale:** Injecting into the input field rather than auto-sending gives users a chance to add context or edit before sending. The structured format with file paths and raw content helps the AI precisely locate and understand the feedback context. A 200-unit prefix of the line is still an exact, greppable substring, while a minified line cannot paste unbounded text into the conversation. A split character would become a lone surrogate, which the server's JSON parser rejects, failing the whole send.

---

### REQ-PF-010: Unsaved Notes Warning

WHEN user taps back/close with unsaved notes
THE SYSTEM SHALL display a confirmation dialog: "You have N unsaved note(s). Discard them?"
AND provide Cancel and Discard options

WHEN user confirms discard
THE SYSTEM SHALL clear all notes and close the prose reader

WHEN user cancels
THE SYSTEM SHALL return to the prose reader with notes preserved

**Rationale:** Prevents accidental loss of annotation work.

---

### REQ-PF-011: Note Persistence Within Session

WHILE prose reader is open for a file
THE SYSTEM SHALL maintain notes in memory

WHEN prose reader is closed (after send or discard)
THE SYSTEM SHALL NOT persist notes (notes are ephemeral per review session)

WHEN user reopens the same file
THE SYSTEM SHALL start with zero notes (fresh review session)

**Rationale:** Notes are intended for immediate feedback cycles, not long-term storage. Ephemeral notes keep the UX simple.

---

### REQ-PF-012: Responsive Layout

> **Note:** Desktop layout is now defined in `specs/file-explorer/` (REQ-FE-001). This requirement focuses on mobile/tablet behavior and general accessibility.

WHEN viewport is mobile-sized
THE SYSTEM SHALL use full-screen overlay for file browser and prose reader
AND use bottom drawer for annotation dialog and notes panel
AND ensure touch targets are at least 44px

WHEN viewport is desktop-sized
THE SYSTEM SHALL use File Explorer Panel layout (per `specs/file-explorer/`)
AND render prose reader in main content area (not overlay)
AND support mouse hover and click in addition to touch
AND support keyboard navigation (Escape to close dialogs)

**Rationale:** Mobile uses overlays for focus. Desktop uses persistent panels for context.

---

### REQ-PF-013: Loading and Error States

WHEN file content is loading
THE SYSTEM SHALL display a loading indicator centered in the content area

WHEN file fails to load
THE SYSTEM SHALL display an error message with the failure reason
AND allow user to close the reader and return to conversation

**Rationale:** Users need feedback when operations are in progress or have failed.

---

### REQ-PF-014: Open File from Patch Tool Output

WHEN patch tool generates output with unified diffs (see REQ-PATCH-007)
THE SYSTEM SHALL extract all unique filenames mentioned in the diffs
AND display them as a clickable list at the end of the patch output
AND show count of changes per file (e.g., "file.rs (3 changes)")

WHEN user clicks/taps a filename from the extracted list
THE SYSTEM SHALL open that file in the prose reader
AND parse ALL unified diffs for that file across the entire patch output
AND highlight ALL modified lines from all patches with gentle visual indicators
AND auto-scroll to the first modified line
AND allow normal annotation on any line (not just modified lines)

WHEN displaying patch-triggered file view with multiple changes
THE SYSTEM SHALL show a banner indicating "Viewing {filename}: {N} changes from patch"
AND display the full file content (never collapsed or filtered)
AND merge all modifications into a single set of highlighted lines
AND use consistent highlighting regardless of how many times a line was modified

WHEN user annotates a line that was modified by any patch
THE SYSTEM SHALL prefix the note with "[Changed line]" automatically
AND allow the user to edit or remove this prefix

**Rationale:** When multiple patches modify the same file, users need a unified view showing all changes together. This prevents confusion from viewing the same file multiple times with different highlights. Extracting unique files and showing change counts helps users prioritize which files to review. Integration with REQ-PATCH-007 ensures consistency with patch tool output.

---

### REQ-PF-015: System-Triggered Prose Reader for Task Approval

WHEN a conversation enters AwaitingTaskApproval state
THE SYSTEM SHALL automatically open the prose reader with the plan content
  from the serialized state (title, priority, plan text — NOT from a file on disk)
AND SHALL NOT require user navigation to find or open the file
AND SHALL display an approval toolbar alongside the standard annotation interface

WHEN the prose reader is opened by the system for task approval
THE SYSTEM SHALL clearly indicate that this is a pending task plan awaiting review
AND prevent the user from closing the prose reader without choosing an action
  (Approve, Discard/Reject, or Send Feedback/Request Changes)
AND suppress back/Escape-to-close — the user MUST choose an explicit action
AND a close/dismiss icon counts as the Discard/Reject action only when it opens
  the discard confirmation flow rather than passively closing the reader

WHEN the conversation leaves AwaitingTaskApproval state (for any reason)
THE SYSTEM SHALL automatically close the task approval prose reader

**Rationale:** The task approval flow must be impossible to miss — it is a deliberate
pause for human oversight, not a passive notification. Automatic opening removes the
finding-and-opening friction and makes the required action obvious. Preventing casual
close (without an explicit choice) ensures the user makes a deliberate decision rather
than accidentally dismissing the review.

**Cross-references:** REQ-PROJ-003, REQ-PROJ-004, REQ-BED-028

---

### REQ-PF-016: Approve, Discard, and Feedback Actions for Task Approval

WHEN prose reader is in task approval mode
THE SYSTEM SHALL display action affordances for approval, discard/reject, and feedback/request changes
AND the discard/reject affordance MAY be either an explicit labeled action or a close/dismiss icon
AND an icon-only discard/reject affordance SHALL expose an accessible name that identifies the discard/reject action

WHEN user taps an approval action
THE SYSTEM SHALL resolve the approval with an approved outcome
AND close the task approval prose reader
AND the system SHALL perform all git operations (write task file, commit, branch,
  checkout) as defined in REQ-PROJ-004

WHEN user taps the discard/reject affordance
THE SYSTEM SHALL display a confirmation: "Discard this plan? The conversation will
return to Explore mode."
AND on confirmation, resolve the approval with a rejected outcome
AND close the task approval prose reader
AND NOT perform any git operations (no file was written, nothing to clean up)

WHEN user annotates lines and taps a feedback/request-changes action
THE SYSTEM SHALL format the annotations as a structured message (per REQ-PF-009 format)
AND deliver the formatted feedback to the agent as a user message (NOT a tool result —
  the propose_task tool result was already persisted when entering AwaitingTaskApproval)
AND close the prose reader
AND transition the conversation to Explore/Idle
AND clear annotations after sending

The agent may revise the plan and call `propose_task` again, which re-enters
AwaitingTaskApproval and opens a fresh prose reader with the updated plan content.
No content reload or keep-open behavior is needed — each feedback cycle is a clean
mount/unmount of the prose reader.

**Rationale:** The user's choices remain explicit even when the destructive terminal
decision is framed as a close/dismiss affordance. Approval and discard/reject are
terminal decisions; feedback/request changes is iterative but each round is a clean
cycle (close, agent revises, reopen). The discard confirmation prevents accidental loss
of task proposals that the agent may have worked to produce.

**Cross-references:** REQ-PROJ-003, REQ-PROJ-004, REQ-BED-028


---

### REQ-PF-017: Focused Markdown Review

WHEN a Markdown file is open in an available wide-desktop pane
THE SYSTEM SHALL offer a labeled Fullscreen action
AND SHALL preserve the same file identity, rendered document, reading position, active find state, annotation state, notes panel state, and pending notes while entering focused review

WHILE focused review is active
THE SYSTEM SHALL render the viewer as a dismissible takeover above the conversation
AND SHALL keep notes visible and operable
AND SHALL offer a labeled Return to pane action

WHEN the user sends feedback from focused review
THE SYSTEM SHALL send the complete pending-note pile through the conversation feedback action
AND SHALL return to the pane only after sending succeeds
AND if sending fails SHALL remain in focused review, retain every pending note, and announce the failure visibly and accessibly

WHEN the user requests Return to pane with no pending notes
THE SYSTEM SHALL return immediately while preserving document, reading position, and find state

WHEN the user requests Return to pane with pending notes
THE SYSTEM SHALL offer exactly Send feedback and return, Discard notes and return, and Keep reviewing
AND SHALL return only after successful send or explicit discard
AND SHALL NOT silently transfer or drop pending notes into the pane session

WHEN Escape is pressed in focused review
THE SYSTEM SHALL dismiss annotation entry, return confirmation, and find in their established precedence before requesting Return to pane
AND the header close action SHALL remain distinct from Return to pane and retain the viewer's unsaved-note protection

WHEN a pane is unavailable at the active viewport width
THE SYSTEM SHALL keep the Markdown viewer usable as an overlay
AND SHALL NOT show a pane/fullscreen presentation control

Finalized conversation-message Markdown SHALL provide the same focused-review and bounded-feedback behavior with message-scoped annotation anchors.
Task approval SHALL remain a purpose-built decision surface outside this viewer-slot presentation flow.

### REQ-PF-018: Inline Conversation Reactions

WHEN the user selects non-empty rendered text wholly within one finalized assistant message
AND the conversation has an eligible current message draft
AND the selection uses a fine pointer or keyboard
THE SYSTEM SHALL immediately show an initially single-line reaction pill near the selection
AND SHALL preserve the selected text and stable source-message identity when the input receives focus
AND SHALL NOT focus the input merely because text was selected.

WHEN such an eligible selection is made using touch or a coarse pointer
THE SYSTEM SHALL instead show the reaction pill as a compact dock above the current composer
AND SHALL show a short source preview above the full-width comment editor
AND SHALL preserve the exact selected text, source identity, and native range before input focus clears the native selection
AND SHALL NOT open the software keyboard merely because text was selected.

THE SYSTEM SHALL leave native selection, selection handles, copying, context menus, and scrolling available
AND SHALL exclude editable fields, tool interfaces, streaming content, and selections spanning messages from reaction entry.

WHILE a passage has an open reaction or an annotation in the current message draft
THE SYSTEM SHALL visibly highlight that exact passage independently of native text-selection focus
AND SHALL restore the highlight when the source passage mounts after transcript virtualization.

THE SYSTEM SHALL wrap reaction text and grow the input vertically as soon as it exceeds the visible line width
AND SHALL shrink the input when text is removed
AND SHALL bound its height to fit the visible viewport, using vertical scrolling for longer reactions
AND SHALL provide explicit Add to message and dismiss controls.

WHEN floating reaction text no longer fits beside its action controls
THE SYSTEM SHALL give the comment editor the full pill width above the controls
AND SHALL keep the Add to message and dismiss controls together on one row.

WHEN floating reaction text fits beside its controls again
THE SYSTEM SHALL return to the compact single-line presentation.

WHEN the selected passage leaves the transcript viewport or its row unmounts
THE SYSTEM SHALL retain an unfinished reaction in a compact dock with a reaction preview and Return to passage action.

WHEN Return to passage is activated
THE SYSTEM SHALL navigate using the source occurrence, restore its exact passage after the virtualized row mounts, and reopen the pill without autofocus.

WHEN the user manually scrolls the source passage back into view
THE SYSTEM SHALL restore the pill automatically.

THE SYSTEM SHALL keep the pill and dock inside the visible viewport and account for viewport changes caused by the software keyboard
AND SHALL keep the touch/coarse-pointer dock directly above the current composer as their geometry changes.

**Rationale:** Users compose feedback while reading without leaving the transcript or sacrificing ordinary platform text interactions.

### REQ-PF-019: Add Reaction to Draft

WHEN the user activates Add to message with a non-blank reaction
THE SYSTEM SHALL add one annotation card owning the complete selected quotation, its source identity, and the reaction to the current draft exactly once
AND SHALL preserve existing draft text, including intervening edits and whitespace
AND SHALL NOT submit a message, write to the clipboard, or modify the review-note collection.

THE SYSTEM SHALL give each annotation a stable number and comment preview, and a source excerpt that is visible or exposed as an accessible description
AND SHALL preserve creation order and existing numbers across additions, edits, and deletions
AND SHALL pair visible source passages with their stable annotation numbers without obscuring or changing the message text
AND SHALL group source markers when multiple annotations begin on the same rendered line.

WHILE the viewport is wider than 1024 CSS pixels
THE SYSTEM SHALL show above the ordinary composer only a chip with a target at least 44 CSS pixels tall that states how many notes are attached, how many are out of view, and offers no bulk removal
AND SHALL, when the conversation has a card margin (REQ-CONV-014), show for each annotation whose passage is rendered a card beside that passage with its number and comment preview
AND SHALL, when it has an icon gutter, show for each rendered line that begins an annotated passage one marker identifying every annotation on that line, whose activation opens a non-modal popover of those annotations
AND SHALL, when it has no margin, expose every number of a grouped source marker beside the passage
AND SHALL give cards, markers and popover rows targets at least 44 CSS pixels in both dimensions, and keep cards and markers from overlapping or extending the transcript's scroll range
AND SHALL keep an annotation with no card or marker reachable from the chip and count it as out of view
AND SHALL draw no border, fill or shadow on cards, markers or the chip at rest, with their text at a contrast of at least 4.5:1
AND SHALL NOT change the width of message content or the reader's position when annotations are added, removed or sent
AND SHALL distinguish the exact source passage and matching number while its card, marker, popover row or sheet row is hovered or keyboard-focused, while its annotation is open for editing, and after a successful jump to it until focus leaves the chip.

WHEN a transcript selection is dragged or released over a card or marker
THE SYSTEM SHALL resolve it to the transcript line at the pointer's height, so that it can still be annotated, and SHALL keep activation of the card or marker by its own press.

WHILE the viewport is at most 1024 CSS pixels wide
THE SYSTEM SHALL present pending annotations above the ordinary composer only as a chip at least 44 CSS pixels tall that states how many notes are attached and offers no bulk removal
AND SHALL expose every number of a grouped source marker, keeping separate markers from overlapping
AND SHALL distinguish the exact source passage and matching number while its sheet row is focused, while its annotation is open for editing, and after a successful jump to it until focus leaves the chip.

WHEN the user activates the chip
THE SYSTEM SHALL open a modal sheet, presented from the bottom on the compact layout, listing the annotations in creation order
AND SHALL give each row controls for opening it, showing the passage in the conversation, and removing the annotation, each at least 44 CSS pixels in both dimensions
AND SHALL indicate how many rows are hidden above or below when the list scrolls
AND SHALL keep the sheet open and every row in place until the sheet closes, leaving an inert placeholder where an annotation has been removed or its submission accepted.

WHEN the user repeats a tap or click at the point that removed a sheet row, or that replaced the sheet and editor with each other
THE SYSTEM SHALL NOT remove another annotation or submit a message as a result of that repetition.

WHEN the user selects an annotation card, popover row or sheet row
THE SYSTEM SHALL open a modal showing the complete source quotation and the comment while keeping the source passage fixed
AND SHALL replace the sheet or popover, if open, with that modal, so that one modal is open at a time
AND SHALL provide return to the exact source passage through transcript navigation
AND SHALL, unless the annotation's submission is in flight or the draft is read-only, make the comment editable, save edits to the draft as they are typed, and provide deletion.

WHEN the annotation editor is dismissed
THE SYSTEM SHALL retain comment edits and, without scrolling the conversation, return keyboard focus to the card, marker or sheet row it was opened from, or to the chip when that is not present; on the compact layout reopen the sheet with focus on its row.

WHEN the sheet is dismissed
THE SYSTEM SHALL return keyboard focus to the chip, or to the ordinary composer when no annotations remain, without scrolling the conversation.

WHEN the user deletes an annotation from the editor or its sheet row
THE SYSTEM SHALL close the editor, if open, and return focus to an adjacent card, marker or sheet row, or to the chip when none is present
AND SHALL, when no annotations remain, return focus to the ordinary composer, first waiting for the user to dismiss the sheet if it is open
AND SHALL return focus to the chip when annotations remain but neither the editor nor the sheet stays open.

WHEN the user requests a return to a source passage from the editor or the sheet
THE SYSTEM SHALL close the open modal only if the passage is found
AND SHALL otherwise retain the annotation and the modal and explain that the passage is unavailable.

WHILE an annotation's submission is in flight
THE SYSTEM SHALL prevent editing and removing it
AND SHALL, in the sheet, show that it is sending, leave its remove control inert, and keep opening it for read-only inspection and return to its source passage available.

WHEN the annotation presentation changes
THE SYSTEM SHALL keep an open editor or sheet open with its focus and comment unchanged
AND SHALL close the popover
AND SHALL move focus held by a card, marker or popover row to the same annotation's card or marker, or else to the chip, and SHALL NOT move it to the ordinary composer while annotations remain.

WHEN an annotation card is removed
THE SYSTEM SHALL remove that annotation and its source highlight together without changing unrelated draft text or annotations.

WHEN a composer quick action submits its own prompt
THE SYSTEM SHALL preserve ordinary draft text and pending annotations.

WHEN the user submits the message
THE SYSTEM SHALL format the submitted annotation cards with their source identities and complete quotations alongside ordinary message text
AND SHALL isolate quoted content from surrounding Markdown delimiters
AND SHALL retain the submitted cards and highlights until submission is accepted by the ordinary message-delivery path.

WHEN submission is accepted
THE SYSTEM SHALL clear only the submitted annotation cards and their highlights, preserving annotations and text added during submission.

WHEN the ordinary delivery queue accepts ownership of a submitted message
THE SYSTEM SHALL keep subsequent transport failures and authoritative acknowledgements in that delivery workflow
AND SHALL NOT create an editable annotation copy of a message still owned by delivery.

WHEN submission fails before message-delivery ownership is accepted
THE SYSTEM SHALL retain the annotations and highlights and make the comments editable again.

WHEN append succeeds
THE SYSTEM SHALL dismiss and clear the reaction input and acknowledge the addition accessibly
AND SHALL preserve the transcript reading position without focusing the composer.

THE SYSTEM SHALL visibly label the action Add to message and use an append-oriented icon
AND SHALL support Cmd/Ctrl+Enter to add and IME composition without accidental addition.

WHEN a visible anchored pill is unfocused and the user presses unmodified Enter outside another interactive control
THE SYSTEM SHALL focus the reaction input without scrolling or appending.

THE SYSTEM SHALL leave Enter behavior in other inputs and controls unchanged
AND SHALL NOT append or submit on plain Enter inside the reaction input.

### REQ-PF-020: Temporary Reaction Ownership

WHILE a reaction contains typed text
THE SYSTEM SHALL retain its original quote and source identity across selection changes, source virtualization, and viewer transitions
AND SHALL require successful addition or explicit discard before replacing that reaction.

WHEN the user navigates between conversations within the same application session
THE SYSTEM SHALL retain each typed reaction under its owning conversation
AND SHALL NOT append a reaction into a different conversation's draft.

WHEN the destination is unavailable or append fails
THE SYSTEM SHALL retain the reaction and explain the unavailable or failed action.

WHEN the user requests dismissal of a typed reaction
THE SYSTEM SHALL collapse the pill to a compact inline Keep and Discard confirmation
AND SHALL preserve the pill's width and top border while showing the confirmation
AND Keep SHALL restore the editor and its text from that top border, subject to visible-viewport bounds
AND Escape SHALL resolve that local interaction before any enclosing navigation.

Temporary reactions and annotation cards are session-local; refresh recovery and cross-device synchronization are not guaranteed. Ordinary draft text follows its own persistence contract.

### REQ-PF-021: Touch Access to Message Review

WHERE message review is available
THE SYSTEM SHALL provide an explicit, accessible Review action on assistant messages that opens the existing message reviewer without a context-menu gesture
AND SHALL retain desktop sidepanel/fullscreen entry and the existing batch-note workflow
AND SHALL omit pane/fullscreen choices when the viewport does not support a pane
AND SHALL provide touch targets of at least 44 by 44 CSS pixels.
