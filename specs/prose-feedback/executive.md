# Prose Feedback UI - Executive Summary

## Approved pill integration

Inline reactions become editable annotation cards in the current composer. Each card owns its source and comment; source passages remain highlighted while entering and staging annotations, independently of native selection. Cards form a compact overlapping stack with stable numbers and source/comment previews. Selecting a strip opens a modal for autosaved comment edits, deletion, and source return. Each exposed strip is 44px tall; larger collections scroll within a bounded stack. The send boundary formats the submitted batch into ordinary message text, clearing only accepted cards and highlights while preserving later draft work. Failed annotated submissions return to editable cards only before delivery ownership is accepted. The ordinary delivery queue owns submitted text across transport errors and delayed acknowledgements. Explicit admission rejection restores editable annotations; generic delivery failures remain in the ordinary failed-message queue, without an editable annotation copy. Quick actions use the same delivery path without consuming ordinary draft text or annotations. Cards are session-local; ordinary text draft persistence remains unchanged. ADR-255 records the compact presentation and retains ADR-254’s draft/highlight ownership.

The `ReactionPill` is integrated into ordinary conversation transcripts. It starts one line tall and wraps and grows as reaction text fills the visible width, shrinking again after deletion. Very long reactions scroll vertically within a bounded editor. Fine-pointer and keyboard selection retains the floating pill; touch/coarse-pointer selection immediately uses the same pill as an unfocused dock above the current composer, with a short source preview. The dock follows composer and visual-viewport geometry when the software keyboard opens. The production-component fixture retains its long virtualized history. Enter focuses an anchored pill without automatic focus on selection; Cmd/Ctrl+Enter appends. Source return loads older history when needed and restores the exact source occurrence and its unfinished reaction, and explicit dismissal offers Keep/Discard. ADR-253 supersedes the fixed-height presentation in ADR-057.

## Requirements Summary

Floating reactions keep empty and short entries on one compact row. As text outgrows the space beside the labeled action, the editor uses the full pill width and the grouped Add to message/dismiss controls move below it. Shortening the comment restores the compact row. Browser capture assertions exercise full-width expansion, shrinking and re-expansion, and the retained discard/Keep geometry on desktop as well as the touch layout.

Draft annotation strips share the desktop transcript's reading width and show a total count plus counts hidden above/below their bounded scroller. Number markers beside mounted source passages correspond to the stable card numbers; overlapping markers are grouped. Hover, keyboard focus, and modal selection emphasize the exact source range and its matching number without changing source text or native selection. These affordances extend REQ-PF-019.

Annotation design iteration has fifteen direct Ladle stories under `Annotations`, seeded through the conversation-owned production draft, source navigation, and send actions. `./dev.py qa annotations` uses `phoenix-browser` to generate sixty desktop/mobile, light/dark screenshots and a filtered side-by-side gallery with composer-height measurements. The focused-card story exposes exact source emphasis. The workflow is documented in `docs/qa/annotations.md`; generated artifacts stay under the ignored `ui/qa-artifacts/annotations/` directory.

The touch dock places the source preview and actions in a header above a full-width comment editor. Discard confirmation collapses to one compact row while preserving the expanded pill’s top edge and width. Keep restores the editor and its text. The screenshot run checks full editor width below the source, compact confirmation height, unchanged top edge/width, and restored text and geometry.

Chromium fixture checks cover automatic wrapping and shrinking, long unbroken text, bounded vertical scrolling, and desktop and 390px layouts, including a growing touch dock above the composer. Appending a wrapped reaction preserves the existing draft and transcript scroll position without sending a message. The fixture serves an empty reminder list so the status-bar reminder item does not show an unexpected-request error.

Inline conversation reactions (REQ-PF-018–021) use `InlineReactionStore` for the unfinished entry and the draft owner's `AnnotationDraftStore` for editable cards. `useAnnotationHighlights` restores exact source ranges after virtualization; `DraftAnnotationCards` provides the compact stack and modal comment editing, removal, and paged source navigation. Tests cover stable labels/order, Escape retaining edits, focus restoration, deletion, unavailable source return, and accepted in-flight removal. The production-page fixture `product-conversation--inline-message-reactions` includes a long answer, code, a table, historical messages with repeated sequence numbers, and an existing draft. Chromium verification covers native-selection loss on input focus, multiple cards and highlights, comment edits, individual removal, actual source unmount/return, a failed HTTP submission with draft retention, successful serialization and cleanup, and 390px layout containment. The action uses ListPlus with the label Add to message; the existing batch message reviewer stays separate.

Focused tests cover source pinning, draft edits during reaction entry, duplicate activation, destination loss, navigation/remount retention, native context-menu pass-through, IME handling, Escape, lossless fenced quotations, touch-versus-desktop presentation, source capture before focus, no autofocus, and visual-viewport/composer placement. Browser verification in Chromium covers actual mouse selection, draft append with unchanged transcript scroll position, native copying of a multiline code selection, repeated appends, and the existing historical-message reviewer and older-answer append at 390px width. Native iOS Safari/PWA and Android selection-menu, handle, scrolling, and software-keyboard acceptance is **not yet verified on devices**; desktop viewport or touch emulation is not a substitute.

The Prose Feedback feature enables users to browse project files and provide structured, line-level feedback to the AI agent. On mobile/tablet, users open a file browser overlay from the conversation interface, navigate directories, and select text files to review. On desktop, the File Explorer Panel (`specs/file-explorer/`) provides persistent file browsing. Selected files display in a reading view with appropriate formatting (rendered markdown, syntax-highlighted code, or plain text). Long-pressing on any line opens an annotation dialog where users type a note about that specific content. Notes accumulate in a session-local collection, visible via a badge and expandable notes panel. Users can review, delete, or jump to annotated lines before sending. When ready, tapping Send formats all notes into a structured message showing the absolute file path, line numbers, and complete raw line content (for greppability), then injects this into the message input. Additionally, patch tool output displays a summary of modified files with change counts, allowing users to click any file to review it with all modifications highlighted. Closing the reader with unsaved notes prompts for confirmation.

## Technical Summary

This feature consists of two main parts: FileBrowser and the file-viewer stack. On mobile, FileBrowser renders as a modal overlay; on desktop, it's superseded by the File Explorer Panel (`specs/file-explorer/`). The FileBrowser fetches directory listings from a backend API endpoint and manages navigation state. It detects file types by extension, sorts items (directories first, then alphabetical), and displays metadata like size and modification time.

File selection opens the file viewer. `FileViewer` is the loader: it fetches `/api/files/read`, then classifies the result into a typed `MetaViewerPayload` (markdown / code / text / html / image). Openability and the text/image split are decided once on the server (`FileViewerKind`, the same classification used by the file listing, search, and quick-open) and never re-derived on the client. Render-kind classification is owned by `classifyViewerFile`, which trusts the server's `TextCategory` (the markdown/code/config/plain split from REQ-PF-004) and only layers on the html split — for the source/preview toggle — and the syntax-highlighter language, so the extension→category table is not duplicated between client and server. `MetaViewer` routes a resolved payload to one focused body renderer (`MarkdownViewerBody` via `react-markdown` + GFM, `CodeViewerBody` via `react-syntax-highlighter`, `TextViewerBody`, `HtmlViewerBody`, `ImageViewerBody`) and owns the cross-cutting concerns (scroll restoration, copy, select-all, jump-to-line, the html source/preview toggle, and in-viewer find for eligible text surfaces per `specs/viewer-find/`). On mobile it renders as a full-screen overlay; on desktop, in the main content area. Long-press detection uses touch event handlers with a 500ms timer that cancels on movement. Review notes live in the conversation-scoped `ReviewNotesContext`; the add/jump/send/clear lifecycle is shared via `useDocumentReviewNotes` (files and conversation messages) and `useDiffReviewNotes` (diffs). The notes panel uses a bottom-drawer pattern with slide-up animation. Formatted output includes the absolute file path and uses markdown quote blocks for raw line content.

Task approval is a separate component, `TaskApprovalReader`, not part of the MetaViewer file-review stack. On ordinary ProductConversation routes, `ProductConversationPage` owns this canonical blocking overlay and its approval-driven navigation, while the embedded transcript surface does not independently own or reopen it. When the backend emits a `TaskApprovalRequested` SSE event, the UI opens it on the specified task file and renders an approval toolbar with **Continue here**, **Start in new conversation**, Discard, and Send Feedback actions. Feedback routes back to the agent; approval or discard resolves the `AwaitingTaskApproval` state. It is kept separate deliberately: its lifecycle is task approval (a phase-driven overlay that layers on top of the viewer slot, see `specs/viewer_slot/`), not file review; its notes are local and sent as approval feedback rather than added to the conversation review pile; and it is non-dismissible. It reuses the shared annotation long-press idiom but not the `ReviewNotesContext`-bound hooks, since the anchor and submission semantics differ. It does, however, participate in the shared in-viewer find behavior: the topmost task-approval overlay owns `Cmd/Ctrl+F`, autofocuses the find query, and closes find on Escape before any enclosing viewer or route-level Escape behavior.

## Status Summary

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-PF-001:** Browse Project Files | ✅ Complete | Mobile overlay; desktop uses File Explorer Panel |
| **REQ-PF-002:** File Listing Display | ✅ Complete | Size, time, icons, sorting, disabled non-viewable (binaries) |
| **REQ-PF-003:** File Browser Navigation | ✅ Complete | Persistent expansion state per conversation |
| **REQ-PF-004:** File Type Detection | ✅ Complete | Backend extension-based detection |
| **REQ-PF-005:** Open File for Review | ✅ Complete | Mobile overlay; desktop in main content |
| **REQ-PF-006:** Select Content for Annotation | ✅ Complete | Long-press with 10px threshold |
| **REQ-PF-007:** Add Annotation Note | ✅ Complete | Dialog with keyboard shortcuts |
| **REQ-PF-008:** View and Manage Notes | ✅ Complete | Badge, notes panel, jump-to-line |
| **REQ-PF-009:** Send Notes to Conversation | ✅ Complete | Grouped by file; quoted line capped at 200 UTF-16 units on a character boundary (`safePrefix`, ADR-282) |
| **REQ-PF-010:** Unsaved Notes Warning | ✅ Complete | Confirmation dialog |
| **REQ-PF-011:** Note Persistence Within Session | ✅ Complete | Notes cleared on close |
| **REQ-PF-012:** Responsive Layout | ✅ Complete | Mobile overlay; desktop per `specs/file-explorer/` |
| **REQ-PF-013:** Loading and Error States | ✅ Complete | Loading indicators, error messages |
| **REQ-PF-014:** Open File from Patch Tool Output | ✅ Complete | PatchFileSummary with diff parsing |
| **REQ-PF-015:** System-Triggered Prose Reader for Task Approval | ❌ Not Started | Auto-opens on AwaitingTaskApproval state entry |
| **REQ-PF-016:** Approve, Discard, and Feedback Actions for Task Approval | ❌ Not Started | Three-action toolbar; iterative feedback loop |
| **REQ-PF-017:** Focused Markdown Review | ✅ Complete | Wide-desktop prose/message/review takeover; bounded send/discard/keep feedback resolution |
| **REQ-PF-018:** Inline Conversation Reactions | ✅ Complete | Floating desktop pill; composer-anchored touch dock; exact source return |
| **REQ-PF-019:** Add Reaction to Draft | ✅ Complete | Lossless exactly-once append without send or composer focus |
| **REQ-PF-020:** Temporary Reaction Ownership | ✅ Complete | Conversation-scoped session ownership with Keep/Discard |
| **REQ-PF-021:** Touch Access to Message Review | ✅ Complete | Explicit Review action with existing reviewer workflow |

**Progress:** 19 of 21 complete

## Prerequisites

- ✅ Backend API endpoints: `/api/files/list` and `/api/files/read` implemented
- ✅ npm dependencies: `react-markdown`, `remark-gfm`, `react-syntax-highlighter`, `lucide-react`
- ✅ File browser button integrated in InputArea component

## Related Specs

- `specs/file-explorer/` — Desktop File Explorer Panel (supersedes overlay file browsing on desktop)
- `specs/viewer-find/` — Shared in-viewer find behavior for MetaViewer surfaces and task approval readers

Paged-return regression coverage includes successive pages, failed-load retry, exhaustion, cancellation on discard/navigation, and a production-page fixture with a retained source absent from the initially loaded snapshot. Pagination completion is carried through the existing history loader; the virtual transcript remains the physical positioning owner.
