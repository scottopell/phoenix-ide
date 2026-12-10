# ADR-375: Coordinator extensions are operator-activated, source-bound and policy-gated

- **Status:** Accepted
- **Date:** 2026-12-10
- **Affects:** REQ-CEXT-001–008; REQ-MCP-001, REQ-MCP-014; REQ-SK-006, REQ-SK-008

## Context

The Global Coordinator is built without MCP and with only authenticated built-in
skills. Ordinary conversations share one MCP pool that reads
`$CWD/.mcp.json` and other files shared with other tools, and discover skills
from the project tree. The operator wants Ember to use their own MCP servers and
skills. Reusing the ordinary pool or scanners would import project and
ordinary-conversation extensions into a conversation that holds standing
Authority and unsandboxed tools.

## Options considered

1. **Reuse the shared MCP pool and filesystem skill scanners for Ember.**
   Least code. Imports project files, shares credentials and server names with
   ordinary conversations, and mixes external skills with the authenticated
   catalog.
2. **Operator-owned roots with inert definitions, activated per identity (chosen).**
   New small loader, separate pool, separate skill tool. More code, but every
   input is operator-controlled and every exposure is explicit.
3. **Store policy in SQLite or add a settings API.** Gives hot reload and a UI,
   but adds persistence, migrations and a new write surface that can itself be
   reached by conversations.

## Decision

Extensions come from `/etc/phoenix-ide/` and the user config root only, behind
a full trusted-path check. Definitions are inert until an activation in the same
scope names them for a Coordinator product conversation identity; a name in both
scopes keeps the system entry so one scope cannot reconfigure what the other
activated. One effective policy per identity gates both advertisement and
dispatch, including the dynamic MCP fallback. External skills use a separate
`external_skill` tool; the authenticated `skill` tool is untouched. Policy is a
startup snapshot; restart reloads. OAuth-authorized servers are rejected for
this surface.

## Consequences

- Operators edit two small TOML files and restart; no UI, API or database change.
- A user cannot override a system definition; they rename instead.
- Companion files, arguments and OAuth flows for external skills and servers are
  not supported.
- Tool-level allowlists are the only finer-grained control; Authority text still
  governs whether Ember should use a state-changing external tool.
