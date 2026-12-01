# iOS Markdown: citations, in-app paths and file paths

The web opens `@conv:` and `@transcript:` citations, in-app paths such as `/c/<id>`, and file paths from conversation Markdown. The native client shows their text without a link (`specs/ios_client/markdown_parity.md`).

- `@conv:` and in-app conversation paths: open the conversation.
- `@transcript:`: open the transcript at the cited message.
- File paths: depend on a native file viewer (REQ-IOS-019, deferred).

Routing must accept only the forms the web accepts (`conversationMarkdown.test.tsx`), and unsafe or malformed ones stay text.
