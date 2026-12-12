# Complete iOS vNext tool-output rendering

## Outcome

Give every current Phoenix tool invocation and result an intentional, legible native presentation.

## Dependencies

Unblocked now that message annotations (42005) are done: this is audit Phase 3 work, and both edit the message views. The `patch` renderer comes first. The fixture harness is done, and renderers do not depend on the migration.

## Scope

Inventory the shipped tool registry and wire payloads, group tools by renderer family, and create numbered leaf tasks such as `ios-tool-010-...`. Each leaf task owns one narrow renderer or shared family, representative lifecycle/error cases, and focused fixture/test evidence.

Preserve a conspicuous generic fallback for genuinely unknown future tools; do not use it to hide known unimplemented tools.

## Acceptance

- Every shipped tool is cataloged as specialized, intentionally shared, or explicitly queued.
- Pending, running, completed, failed, malformed, empty, long, and unknown cases remain visible.
- Invocation/result pairing and typed payload distinctions are preserved.
- Agents can take the next ready numbered tasks without reopening renderer-wide design.

## Out of scope

Grounding/file browsing and prose-reader interactions.

## Catalog

Every tool the server installs, by the renderer family it gets on iOS. Sources: the registries in `crates/phoenix-tools/src/lib.rs` (`read_only_tools`, `write_tools`, `browser_tools`, `parent_coordination_tools`, `explore_coordination_tools`, `sub_agent_terminal_tools`, `parent_terminal_tools`; `explore_*`, `standard`, `direct`), Ember's tools in `crates/phoenix-ide/src/coordinator_tools.rs` and `conversation_action_tools.rs`, and MCP tools, installed under names the server does not know in advance. Web renderers: `ui/src/components/MessageComponents.tsx`, `toolInputDisplay.ts`.

### What iOS renders today

- **Natively:** `bash` (outcome header, collapsed output) and `think` (quote block).
- **Everything else:** the generic card (name and input summary, status line and expandable output).
- **Images in tool results:** the generic card shows the typed `content.images` (both `read_image` and `browser_take_screenshot` send them so). It shows no caption and has no full-screen view, and it ignores older rows' images in `display_data` `{type:"image"}` or in the result text (42028).
- **`display_data`:** already reaches iOS (`Models.swift`, `display_data: JSONValue?`) and no renderer reads it.

### Tools

| Tool(s) | Surface | Payload worth using | Family / leaf task |
|---|---|---|---|
| `bash` | standard, direct | typed envelope | **done** (native) |
| `think` | all | thoughts in input | **done** (native) |
| `patch` | standard, direct; Explore (task-proposal drafts) | `display_data {path, diff}` | **42037 ios-tool-010-patch** (first) |
| `read_file` | all | `display_data {type:"read_file", path, line range, totals}` | 42025 ios-tool-020-read-file |
| `tmux`, `tmux_run`, `terminal_last_command`, `terminal_command_history` | standard (terminal: parent only) | `tmux`, `tmux_run`: one JSON object in `display_data` and another in the text, with the same fields (`tmux`: status, exit code, duration, stdout, stderr; `tmux_run`: run status, window, cwd, command, exit code, captured output) but measured separately (a live `tmux` call gave `duration_ms` 42 in one and 7 in the other); terminal tools: JSON command records in the text, plain-text errors | 42026 ios-tool-030-terminal-family |
| `search`, `keyword_search`, `tool_search` | all | text | 42027 ios-tool-040-search-family |
| `read_image`, `browser_take_screenshot` | all | image content blocks | 42028 ios-tool-050-image-results |
| `browser_navigate`, `_click`, `_type`, `_key_press`, `_resize`, `_wait_for_selector`, `_eval`, `_recent_console_logs`, `_clear_console_logs`, `_snapshot` | all | text | 42029 ios-tool-060-browser-actions |
| `browser_profile` | all | structured `display_data` per action | 42030 ios-tool-070-browser-profile |
| `spawn_agents`, `continue_subagent`, `submit_result`, `submit_partial`, `submit_error` | parent; sub-agent (submit_*) | sub-agent status/outcomes | 42031 ios-tool-080-subagents |
| `ask_user_question`, `post_user_question`, `list_user_questions`, `withdraw_user_question`, `answer_conversation_question` | parent, Explore; Ember | question and answer | 42032 ios-tool-090-questions |
| `present_svg` | all | SVG artifact | 42033 ios-tool-100-present-svg |
| `propose_task`, `skill` | Explore; parent/Explore with a catalog | proposal text; skill name | 42034 ios-tool-110-planning |
| `create_conversation`, `read_conversation`, `continue_conversation`, `close_conversation`, `rename_conversation`, `send_conversation_message`, `search_conversations`, `watch_conversation`, `unwatch_conversation`, `list_watched_conversations`, `read_event_evidence`, `resolve_reference`, `read_authority`, `previous_transcripts`, `query_database`, `work_scope_load`, `prepare_goal`, `read_goal`, `reminders`, `tracking`, `read_automatic_continuation`, `slack_gateway_reply` | Ember (writing-conversation tools also on parents) | text / JSON | 42035 ios-tool-120-coordinator-family |
| MCP and any future tool | dynamic | unknown | 42036 ios-tool-130-unknown-fallback (conspicuous card + a routing test that every catalogued tool reaches its renderer) |

### Order

1. **010 patch:** first, as planned.
2. **050 images**, as tool-result images are not shown at all.
3. **Then:** 020 read_file, 080 sub-agents, 030 terminal, 130 fallback with the routing test.
4. **Then the p3 leaves:** 040, 060, 070, 090, 100, 110, 120.

Each leaf owns its lifecycle cases: running, completed, failed, malformed, empty, long. Each also owns fixture captures, light and dark.

### Not verified yet

- The result shapes of the tmux, terminal, browser_profile and coordinator tools are named from their source files, not read in full. Each leaf task says to check its shape before reusing a parser.
- The surface column was read from the registry functions, not from a run.

## Resolution (2026-12-11)

The umbrella's acceptance is met: every shipped tool is catalogued above, each family has a numbered leaf, and the generic fallback stays conspicuous for unknown tools (42036, with the routing test). Done leaves: 42037 patch, 42028 images, 42025 read_file, 42031 sub-agents, 42026 terminal, 42036 fallback.

Remaining leaves, each a ready task of its own:
- 42027 ios-tool-040-search-family
- 42029 ios-tool-060-browser-actions
- 42030 ios-tool-070-browser-profile
- 42032 ios-tool-090-questions
- 42033 ios-tool-100-present-svg
- 42034 ios-tool-110-planning
- 42035 ios-tool-120-coordinator-family
