# iOS Markdown: citations, in-app paths and file paths

The web opens `@conv:` and `@transcript:` citations, in-app paths such as `/c/<id>`, and file paths from conversation Markdown. The native client shows their text without a link (`specs/ios_client/markdown_parity.md`).

- `@conv:` and in-app conversation paths: open the conversation.
- `@transcript:`: open the transcript at the cited message.
- File paths: depend on a native file viewer (REQ-IOS-019, deferred).

Routing must accept only the forms the web accepts (`conversationMarkdown.test.tsx`), and unsafe or malformed ones stay text.

## Resolution (2026-12-11)

- **Citations:** the Markdown parser (`conversation_link`) accepts the web's forms only and makes of them the web's paths: `@conv:<uuid>` becomes `/c/<uuid>`, and `@transcript:<id>` or `@transcript:<id>#message-<id>` becomes `/transcript?source_transcript=<id>`, at the message. A relative `/c/`, `/product-conversations/`, `/chains/`, `/transcript` or `/global` path is kept. Anything else, and every image, stays as before.
- **Opening:** the app opens these in place of the browser (`ConversationLink`), over the conversation the link was followed from, so going back returns there. A conversation reference resolves to the list's row by id, Product Conversation or slug, as a list tap does; a pinned transcript opens exactly that transcript, scrolled to the message when one is named.
- **Absolute URLs:** stay in the browser, even on this server, as the web's same-origin routing has no counterpart here: links such as a presented SVG's "Open on the web" are meant for the web.
- **File paths:** stay plain text until there is a native file viewer (REQ-IOS-019, deferred).
