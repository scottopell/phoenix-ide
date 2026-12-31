# Render LaTeX math in Phoenix Markdown

A standalone Markdown paragraph such as this must display as centered, typeset “Reachable ⊆ Acceptable” in a conversation or the shared Markdown document viewer:

```markdown
$$
\text{Reachable} \subseteq \text{Acceptable}
$$
```

Render from the original Markdown at display time. Existing Ember messages and reopened histories must work without re-entry, rewriting saved messages, or a migration. Support standalone one-line `$$…$$` and ordinary inline `$…$` too. Keep currency, escaped dollars, fenced/inline code, unfinished streaming input, and unsupported formulas readable. Preserve original Markdown for copy, and preserve existing HTML restrictions, URL safety, and link behavior.

## Implementation

- Start from fresh public `origin/main` in the isolated worktree. Coordinate any overlapping changes with the [Mac owner](@conv:ab063e79-6930-428f-b580-fadd19e8dbf4) and [worker-one](@conv:618accb4-0fa9-4c38-ab1a-dd6c1dd43541), who own mentions and Markdown file links.
- `MarkdownRenderer` takes the prepared tree used by finalized and streaming conversation rendering. Integrate math with `prepareMarkdown` and the conversation disclosure interpreter, not with a pre-render rewrite of the source. The shared `MarkdownViewerBody` runs its own GFM parser with annotation and find hooks. Share math rules and rendering without changing which renderer handles disclosures or links. Preserve positions and adjacent prose behavior.
- Bundle standard KaTeX and its fonts locally. Keep KaTeX trust disabled and leave unrenderable input readable. Don't enable raw HTML or add a separate LaTeX toolchain. Keep display math centered when it fits and contained when wider than the message or viewer. Phoenix.app uses the web UI in WKWebView; qualify the actual shell as well as the browser.
- The native iOS/iPad renderer uses `phoenix-markdown` through `MarkdownParser`, not React. Check the actual projection of the example in conversations and documents. Add a small native improvement if straightforward and consistent with selection/copy; otherwise document the verified readable fallback in the Markdown parity notes. Don't block desktop on a new native math engine.

## Qualification and delivery

- Use generic regression fixtures for standalone and inline math, dollars/code, incomplete streaming, unsupported and untrusted commands, source copy, and coexistence with existing disclosures and links. Update the owning requirements and parity notes to match the supported behavior.
- Verify the real message and document viewer surfaces using disposable fixtures and an isolated server: a saved fixture reopened through history, the Ember message path, and responsive rendering in narrow and dark layouts. Capture visual evidence and note exactly which clients were exercised. No writes to live user chats and no foreground takeover.
- Carry the PR through independent review and required green checks; fix in-scope issues. Report the PR, evidence, and any remaining client gap. Leave merge and deployment to the requester.
