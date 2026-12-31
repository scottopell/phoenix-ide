# ADR-406: iOS tap-only read-only document sheet and explicit web-route handoff

- **Status:** Accepted
- **Date:** 2026-12-28
- **Extends:** ADR-309 (`specs/adrs/309_ios-feedback-starts-from-durable-transcript-annotations.md`)
- **Affects:** `REQ-IOS-010`, `REQ-IOS-019`–`REQ-IOS-021` (deferral preserved), `specs/ios_client/markdown_parity.md`, `crates/phoenix-markdown`, `ios/PhoenixMobile`

## Context

ADR-309 deferred the full iOS grounding, file-browser, and file-prose review annotation suite (`REQ-IOS-019` through `REQ-IOS-021`). That deferral kept the native client focused on durable transcript annotations, but left assistant-emitted inline links to server workspace, worktree, and Coordinator-home evidence documents (such as `[The Phoenix mapping](evidence/example/design.md)` or `src/main.rs:42`), current-conversation `#message-<id>` anchors, and allowlisted non-conversation Phoenix web routes (such as `/settings/mcp` or `/settings/slack#slack-return-<id>`) inert on iOS/iPadOS.

Cross-platform link navigation requires that supported internal targets resolve predictably across Web, macOS Desktop, and iOS without widening server file-access boundaries, equating server paths with local device `file://` URLs, auto-fetching files on render, or synthesizing/forwarding app credentials into Safari.

## Options considered

1. **Keep server file paths and web-only routes inert on iOS** until the full `REQ-IOS-019`–`021` grounding and file-annotation suite ships. Preserves minimal iOS code, but leaves Coordinator evidence documents and workspace links unopenable on iOS/iPadOS.
2. **Build the full file browser and prose-review annotation suite now.** Over-builds beyond link navigation and reopens ADR-309's deferred scope.
3. **Add a narrow tap-only, read-only document sheet + explicit same-origin web-route handoff, while keeping ADR-309's deferral intact.** Closes cross-platform link parity for eligible in-conversation document links, sibling document links, line anchors, `#message-<id>` jumps, and allowlisted web-only routes without adding a file explorer, directory listing, file editing, or file-review annotations.

## Decision

Choose option 3.

1. **Narrow read-only document opening on iOS/iPadOS:**
   - `phoenix-markdown` recognizes ordinary explicit Markdown file link destinations regardless of niche extension (any plausible letter-containing extension such as `.blood` or `.allium`, dotfiles such as `.gitignore`, and known extensionless filenames such as `Makefile`, including sibling and parent-relative `../../...` paths and optional `:line[:col]`, `:line-end`, `#Lline`, or `#Lline-Lend` anchors) and continues rejecting `file://`, custom schemes, credential-bearing URLs, excluded server HTTP namespaces (`/api/`, `/preview/`, `/assets/`, `/share/`), and unrecognized extensionless paths.
   - Tapping an eligible file link inside an active live conversation lexically resolves the target against the conversation's confirmed active server root (`worktree_path ?? cwd` for ordinary conversations; `cwd` for Coordinator Home; nil when archived, unconfirmed, or root `/`). Relative sibling and parent-relative links inside an opened Markdown document resolve lexically relative to the viewed document and must remain lexically inside that same confirmed root.
   - Document bytes are fetched **only on explicit tap** via existing Bearer-authenticated `GET /api/files/read?path=...&cwd=...` (and `/preview/...` for image responses) over the app's configured origin and TOFU TLS pin — never auto-fetched on message render and never resolved against device storage. Client-side `RootBoundPathResolution` performs **lexical** path containment before issuing a request (it cannot resolve server-side symlinks). The server's `/api/files/read` independently enforces its **shared instance-wide canonical file-root allowlist** (all conversation roots, Coordinator Home, and skill roots — not scoped to a single conversation's root); no server access is broadened, and no stronger per-conversation server isolation is implied. Responses are verified as non-redirected, exact same-origin JSON (or `image/*` for previews) so proxy auth redirects or HTML sign-in pages are never treated as documents.
   - Outside-root paths, path traversal escapes, archived histories, unconfirmed live roots, offline state, 404/400/401 responses, and binary/oversized files present explicit unavailable states in the read-only sheet rather than silently failing or falling back to Safari.
   - General file browsing, directory listing, quick-open, file editing, and file-prose review annotations (`REQ-IOS-019`–`REQ-IOS-021`) remain explicitly deferred under ADR-309.

2. **Current-conversation `#message-<id>` anchors:**
   - `phoenix-markdown` and `ConversationLink` accept `#message-<opaque_id>` and jump within the currently viewed conversation (using existing loaded-message search, bounded older-page loading, continuation segment reveal, and missing-message alert).

3. **Explicit same-origin web handoff for allowlisted web-only SPA routes:**
   - `phoenix-markdown` and `ConversationLink` accept only the exact allowlisted non-conversation Phoenix SPA routes (`/`, `/new`, `/terminal`, `/about`, `/usage`, `/codex/login`, `/settings/llm-language`, `/settings/slack`, `/settings/mcp`, and `/s/<token>`), both root-relative and on the exact configured `serverURL` origin (preserving any reverse-proxy subpath).
   - Unrecognized routes (such as `/projects/...` or `/tasks/...`) are never promoted or handed off. Peer and unrelated origins remain external browser links and are never captured as local.
   - Activating an allowlisted web-only route presents an explicit confirmation alert naming the route and host and explaining that Safari uses its own web session without app credentials before opening in Safari. Explicit web escapes (such as `SvgArtifactCard` "Open on the web") remain preserved.

## Consequences

- **Positive:** Coordinator evidence documents, workspace files with line anchors, sibling Markdown docs, `#message-<id>` anchors, and allowlisted web-only routes work consistently on iOS/iPadOS with honest boundaries.
- **Positive:** Zero new server endpoints, zero weakening of server path allowlists, zero credential synthesis/forwarding, and zero file fetches on transcript render.
- **Negative:** iOS users still cannot browse directories or annotate file lines natively (`REQ-IOS-019`–`021` remain deferred).
- **Neutral:** `phoenix-markdown` changes require rebuilding the iOS XCFramework via `scripts/build-ios-markdown.sh` during Mac/CI builds.

## References

- [ADR-309](309_ios-feedback-starts-from-durable-transcript-annotations.md)
- `docs/conversation-link-contract.md`
- `fixtures/conversation-links/matrix.json`
- `specs/ios_client/requirements.md`, `specs/ios_client/markdown_parity.md`, `specs/ios_client/executive.md`
- `ConversationFileTarget`, `RootBoundPathResolution`, `DocumentSheetView`, `ConversationLink`
