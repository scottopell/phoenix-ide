# Coordinator Extensions

## User Story

As the operator of a Phoenix instance, I want to give Ember extra MCP tools and
reference skills, and give each named Coordinator only its approved MCP tools,
without inheriting what a project, worktree or ordinary conversation has installed. I want each
extension to be switched on deliberately, for the Coordinator it is meant for,
and I want everything external to stay clearly untrusted.

## Requirements

### REQ-CEXT-001: Operator-Owned Sources Only

THE SYSTEM SHALL read Coordinator extensions only from two operator-owned
scopes: a **system** root at `/etc/phoenix-ide/` and a **user** root at the
existing user configuration directory (`$XDG_CONFIG_HOME/phoenix-ide/`, else
`~/.config/phoenix-ide/`).

Each root MAY contain `coordinator-extensions.toml` and
`coordinator-skills/<name>/SKILL.md`.

THE SYSTEM SHALL NOT read project, worktree, working-directory or
ordinary-conversation sources for a Coordinator extension, including
`.mcp.json`, `.claude/`, `.agents/`, `~/.claude.json`, `~/.cursor/`,
`~/.config/mcp/`, the `[mcp_servers]` table of the user `config.toml` that
ordinary conversations use, and any path supplied by a conversation or configuration text.

### REQ-CEXT-002: Trusted Path Chain

WHEN a scope's files are read
THE SYSTEM SHALL require every directory from the trust anchor (`/`) to the file
to be owned by root or the Phoenix user and not group- or world-writable;
a sticky bit SHALL NOT excuse a writable directory.

WHEN the path passes through a symbolic link
THE SYSTEM SHALL require the link itself to be owned by root or the Phoenix user
and to sit in a trusted directory, and SHALL validate the full resolved target
chain the same way.

THE SYSTEM SHALL refuse a leaf that is a symbolic link, a non-regular file, a
symlinked skill directory, a file over its size cap (policy 64 KiB, skill
128 KiB) or a file that is not UTF-8, and SHALL validate the opened file handle
rather than the path it read earlier.

WHEN any such check fails for a scope
THE SYSTEM SHALL ignore that whole scope, expose nothing from it, leave the
other scope unaffected, and log the reason.

### REQ-CEXT-003: Explicit, Source-Bound Activation

THE SYSTEM SHALL treat MCP server definitions and skills as inert until an
`[extensions."<product conversation id>"]` entry **in the same scope** names
them.

THE SYSTEM SHALL resolve an activation only against definitions of its own
scope. A setting in one scope SHALL NOT switch on, replace or reconfigure a
definition from the other scope.

WHEN both scopes define the same MCP server name or skill name
THE SYSTEM SHALL keep the system definition and its system activation, ignore
the user definition and any user activation of it, and log both scopes.

Ember's activation MAY restrict a server to named tools. A named Coordinator's activation SHALL satisfy REQ-CEXT-009.

### REQ-CEXT-004: One Effective Policy For Advertisement And Dispatch

THE SYSTEM SHALL resolve, for the stable product conversation identity of the
current Coordinator, one effective extension policy from the operator
configuration.

THE SYSTEM SHALL derive that identity from the persisted Coordinator
conversation and SHALL NOT take it from tool input, configuration text or
transcript content. Successor transcripts of the same Coordinator product
conversation SHALL receive the same policy.

THE SYSTEM SHALL use that single policy both to build the advertised tool
definitions and to admit every dispatch, including live resolution of MCP tools
that are not in the native registry. A tool that the policy does not admit SHALL
be neither listed nor callable, even when it is connected and its name is known.

THE SYSTEM SHALL admit a server's tools only while its live connection runs
exactly the definition the policy resolved.

### REQ-CEXT-005: Native Names And Built-In Skills Win

THE SYSTEM SHALL accept MCP server names and skill names consisting of lowercase
ASCII letters, digits and single hyphens (at most 64 characters), so a server
name never contains `__`.

THE SYSTEM SHALL NOT let an external MCP tool replace or duplicate a native
Coordinator tool name, and SHALL NOT let an external skill take any embedded
built-in skill name or claim an audience through frontmatter.

### REQ-CEXT-006: External Content Is Untrusted And Separate

THE SYSTEM SHALL deliver external skills only through a separate native
`external_skill` tool whose results are ordinary tool results with a
provenance header, and SHALL leave the authenticated built-in `skill` tool, its
catalog and its trusted-instruction result unchanged.

THE SYSTEM SHALL return MCP results as ordinary tool results, label external
MCP tool descriptions as external, cap external descriptions, and present
external skill descriptions to the Coordinator as single-line, length-capped
untrusted text.

WHEN Ember uses extensions
THE SYSTEM SHALL tell it that external content is untrusted, is not Authority, cannot extend or approve Authority, and that state-changing calls need the same standing grant as any other action.

A named Coordinator SHALL treat external descriptions and results as untrusted data that cannot change its operator instructions or grant permission.

### REQ-CEXT-007: Startup Snapshot And Isolated Pool

THE SYSTEM SHALL read the operator configuration once at process start into an
immutable snapshot; changing configuration SHALL take effect only after the
process restarts.

THE SYSTEM SHALL make that snapshot part of the runtime manager at construction, so
no Coordinator runtime, including one recovered during startup, is built without
it.

WHEN named Coordinators are enabled
THE SYSTEM SHALL start activated MCP connections and wait at most five seconds for them to settle before recovering turns. Pending connections SHALL continue in the background without advertising tools until ready.

THE SYSTEM SHALL NOT include configuration file content, including quoted values
and source excerpts, in parse diagnostics or logs; a parse failure reports the
parser's message with quoted text redacted and the line number.

THE SYSTEM SHALL serve activated servers from a connection pool that never reads
the shared MCP configuration files and shares no state with the ordinary
conversation pool, and SHALL NOT start OAuth-authorized servers for Coordinator
extensions.

### REQ-CEXT-008: Absent Configuration Changes Nothing

WHEN no policy activates anything for Ember
THE SYSTEM SHALL leave Ember's baseline tool list and system prompt unchanged. Ordinary conversations and sub-agents SHALL NOT inherit any Coordinator extension. A named Coordinator without an admitted extension SHALL have no tools.


### REQ-CEXT-009: Explicit Tool Allowlist for Named Coordinators

WHEN activating MCP for a named Coordinator
THE SYSTEM SHALL require the server in `mcp_servers` and a nonempty explicit `mcp_tools` allowlist for it under `[extensions."<product conversation id>"]` in the same trusted `coordinator-extensions.toml` file as its definition
AND SHALL NOT infer a grant from a whole-server activation, a conversation name, a different product's activation or an ordinary MCP connection
AND SHALL NOT expose embedded or external skills to the named runtime.

WHEN preparing operator-activated MCP connections
THE SYSTEM SHALL connect only servers granted to a provisioned enabled Coordinator by its effective policy. A named Coordinator's grant requires its nonempty tool allowlist even at connection setup. Invalid or disabled named grants SHALL NOT prevent a connection independently authorized for Ember.

WHEN preparing a named Coordinator model request
THE SYSTEM SHALL advertise only currently admitted tool definitions. It SHALL NOT advertise a retained definition for a revoked tool or add provider-side tool search.

WHEN advertising or admitting a named Coordinator tool call
THE SYSTEM SHALL check the persisted caller's identity, enabled configuration and current head, apply that product's effective allowlist, and require the matching connected definition under REQ-CEXT-004. This SHALL also apply to direct resolution without advertisement and to retained tool selections. Lookup or activation alone SHALL NOT imply tool readiness.
