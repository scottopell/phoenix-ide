Part of 04007. Shared renderer for the text-search tools: `search`, `keyword_search` and `tool_search`. Invocation shows the query (and path or glob); result shows the match count and the matches, monospaced, collapsed past a few lines. Cover: matches, no matches, error, very long output.

## Resolution (2026-12-11)

`search`, `keyword_search` and `tool_search` get cards of their own, reading their results as the web does:
- **search:** hits grouped by file, `[...]` notes such as a results cap, "No matches found.".
- **keyword_search:** relevant files and why, notes, the empty sentinels, and the raw ripgrep fallback.
- **tool_search:** the tools found.

A call shows what it asked for. A result shows how much was found, then the rows, collapsed past eight; a collapsed list never ends on a file heading whose lines are cut. Errors, and output not shaped as the tool's, keep the generic card. Fixture `search`; `SearchResultTests`.
