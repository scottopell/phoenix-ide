Part of 04007. One shared renderer for the browser action tools: `browser_navigate`, `browser_click`, `browser_type`, `browser_key_press`, `browser_resize`, `browser_wait_for_selector`, `browser_eval`, `browser_recent_console_logs`, `browser_clear_console_logs` and `browser_snapshot`. Invocation line as the web summarizes each (ui/src/components/toolInputDisplay.ts): "→ url", "click selector", "type selector = text", and so on. Result: status and the text (console logs and snapshot collapsed). Screenshots are 050; profile is 070.

## Resolution (2026-12-12)

One card for the ten browser actions (`BrowserUseCard`, `BrowserResultCard`).
- **The action:** written as the web's `formatBrowserInput` writes it ("→ url", "click \"sel\"", "type \"sel\" = \"text\"", "key: Meta+Enter", "resize 390x844", …).
- **The result:** its first line (an evaluation's value without its `<javascript_result>` tags). A multi-line or long result, such as console logs or a snapshot, is behind "Show all" (at most 8,000 characters drawn) and copyable.
- Failures keep the generic card.
- Fixture `browser`; `BrowserActionTests`.
