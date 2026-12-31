# Phoenix Conversation Link Navigation Contract

Shared fixture matrix: `fixtures/conversation-links/matrix.json`.

## What Agents Should Emit

- **Conversations (durable, follows rename and continuation):** `[label](@conv:<uuid>)` or `/c/<product-uuid>`. Copy link in the sidebar or header adds the current server origin; it does not grant access. `/c/<slug>` is readable but can change on rename.
- **Exact transcript / exact turn:** `[label](@transcript:<id>)` or `[label](@transcript:<id>#message-<message_id>)`
- **Global Coordinator:** `[Ember](/global)`
- **Workspace / Coordinator-home documents:** ordinary relative or server paths for any text/source file (regardless of extension — e.g. `[design](evidence/example/design.md)`, `[main.blood](main.blood)`, `[Rule](../../other-repo/specs/bedrock/bedrock.allium#L1788)`, `./notes.md`, `src/main.rs:42`, `./Makefile:12`, `.gitignore`)
- **External & peer instance links:** `[label](https://...)` (never credential-bearing URLs)
- **Never emit:** `file://` URLs, `javascript:`, `data:`, `tel:`, `phoenix://`, `vscode://`, `slack://`, or non-existent routes such as `/projects/...` or `/tasks/...`

## Copy for Mac

**Copy Mac deep link** is for macOS app dispatch, not for agent-authored Markdown. The link carries the same product UUID and the originating server. Phoenix for Mac only opens it on the matching configured server, once signed in and after an identity check; it does not switch servers. Older hostless Mac links still target an exact transcript.

## Cross-Platform Behavior

| Target class | Web SPA | macOS Desktop (`Phoenix.app`) | iOS / iPadOS |
|---|---|---|---|
| `@conv:<uuid>`, `/c/:ref`, `/product-conversations/:ref`, `/chains/:ref`, `/global`, `/global/:ref` | In-app React Router `<Link>` (preserves Coordinator return origin from `/global`; full reload from `/s/:token` to enforce auth) | Same in-app navigation in primary `WKWebView` (no popup) | In-app push on `NavigationStack` |
| `@transcript:<id>[#message-<msg>]`, `/transcript?source_transcript=...` | In-app `<Link>`, fails closed if transcript is not a member, auto-paginates and highlights target message/tool | Same in-app navigation in primary `WKWebView` | In-app pinned `exactTranscript: true` push; searches across continuation segments and alerts if absent |
| Exact configured same-origin absolute Phoenix conversation URL (`https://<this-host>/c/...`) | In-app React Router `<Link>` | Same in-app navigation in primary `WKWebView` | In-app navigation when scheme + host + port exactly match configured `serverURL` (explicit web escapes such as `SvgArtifact` "Open on the web" remain external; peer/unrelated origins always open externally) |
| Allowlisted non-conversation SPA routes (`/`, `/new`, `/about`, `/usage`, `/terminal`, `/settings/*`, `/codex/login`, `/s/:token`) | In-app `<Link>` (matched before local file detection) | Same in-app navigation in primary `WKWebView` | Explicit same-origin Safari handoff confirmation (ADR-406; never silently opened, never forwards app credentials, never captures peer origins; unrecognized routes stay plain text) |
| Server / worktree / Coordinator-home file paths (any plausible filename extension such as `.blood`/`.allium`/`.md`/`.rs`, dotfiles, or known extensionless files; sibling and parent-relative `../../...` paths; `:line[:col|-end]` and `#Lline[-Lend]`) | Opens in authorized in-app `FileViewer` via `/api/files/read` (resolving against the viewed file's directory inside `FileViewer` and the conversation root in messages; bounded by server root allowlist; jumps to line/range; inert in archived/shared views; inaccessible files show 404 and unsupported binaries show 400 — distinct from unsupported link syntax) | Same authorized in-app `FileViewer` in primary `WKWebView` | Opens on tap in a root-bound read-only document sheet (`DocumentSheetView`, ADR-406) via Bearer-authenticated `GET /api/files/read` within the confirmed active conversation root (supports sibling and parent-relative links inside the active root and `:line`/`#Lline-Lend`; explicit unavailable state if archived, unconfirmed, offline, outside root, 404, or binary 400; never auto-fetched on render; full file browser/annotations remain deferred by ADR-309) |
| Same-conversation `#message-<id>` | In-app hash jump in current conversation (no `target="_blank"`) | Same in-app jump (no popup) | In-app jump in current conversation (auto-pages older windows and continuation segments; alerts if absent) |
| In-document `#heading` inside `FileViewer` | Scrolls to heading anchor within `FileViewer` | Same | N/A |
| External `https://`, `http://`, `mailto:`, peer Phoenix instances | `<a target="_blank" rel="noopener noreferrer">` (credential-bearing URLs rejected) | Default browser via `NSWorkspace.shared.open` (no popup) | Safari / Mail via `.systemAction` (no credential forwarding) |
| `file://` and unsupported / unsafe schemes (`javascript:`, `data:`, `tel:`, `phoenix://`, `vscode://`, `slack://`, malformed `@conv:`/`@transcript:`, unrecognized relative URLs) | Non-navigable `<span>` with explicit unsupported indication (`data-unsupported-link="true"`, never `<a href="">`) | Same in WebView, plus `WKWebView` cancels literal `file://` and custom schemes | Plain text (rejected by `phoenix-markdown`, never passed to `.systemAction`) |

## Security Boundaries Preserved

- Server paths are never equated with viewer-device local files. Client-side `RootBoundPathResolution` on iOS performs **lexical** containment against the confirmed active conversation root before issuing a request (it cannot resolve server-side symlinks). Server-side `GET /api/files/read` independently enforces Phoenix's **shared instance-wide canonical file-root allowlist** (conversation roots, Coordinator Home, and skill roots — not scoped to a single conversation's root); iOS validates non-redirected, exact same-origin JSON/image responses so proxy auth redirects and HTML sign-in pages are never treated as documents.
- On Web, multi-segment absolute paths outside `/api/`, `/preview/`, `/assets/`, `/share/`, and allowlisted SPA routes (such as `/projects/demo`) remain server-checked file candidates per `REQ-CONV-002` and fail explicitly with 404 in `FileViewer` rather than silently redirecting; on iOS, unrecognized extensionless routes remain plain text.
- **Three-way error distinction:** Unsupported link syntax (`file://`, `javascript:`, custom schemes, credential-bearing URLs, unrecognized extensionless relative routes such as `settings/profile`) renders non-navigable at parse/render time; inaccessible or outside-root files fail explicitly at authorization/read time (HTTP 404 or iOS outside-root unavailable view); unsupported binary files fail explicitly at server content/type classification (`FileViewerKind::Opaque` / UTF-8 validation, HTTP 400).
- **Conservative prose auto-linkification:** Bare prose and inline code auto-linkification requires a path separator (`/`) so bare words, domains, or code identifiers (`self.value`, `obj.method`, `foo/bar`, `v1.0/v2.0`) are never blindly turned into links, while explicit Markdown links (`[main.blood](main.blood)`) accept bare filenames.
- Same-origin checks require exact scheme + host + effective port; peer and unrelated origins never receive internal routing or forwarded credentials.
- `window.open('about:blank')` OAuth flows on macOS Desktop remain isolated in an auth popup titled `"Phoenix Sign In"` that hands off cross-origin OAuth navigation to the default browser and closes itself; non-auth same-origin child windows (e.g. `blob:` diagrams, `/preview/...`) use a separate non-auth child window role with document title syncing while retaining non-primary restrictions.
- Share-page (`/s/:token`) links to owner routes force a full browser navigation so unauthenticated viewers cannot bypass `LoginPage`.
