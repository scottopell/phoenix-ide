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

THE SYSTEM SHALL NOT load project, worktree, working-directory or
ordinary-conversation definitions as Coordinator extensions, including
`.mcp.json`, `.claude/`, `.agents/`, `~/.claude.json`, `~/.cursor/`,
`~/.config/mcp/`, or the `[mcp_servers]` table of the user `config.toml` that
ordinary conversations use. The exceptions are the separate live user catalog under REQ-CEXT-011 and the exact trusted native-user
source verification for a Coordinator's pinned reference in REQ-CEXT-010; that
source SHALL NOT be imported as an extension definition. The system SHALL NOT accept any path
supplied by a conversation or configuration text.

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

THE SYSTEM SHALL treat extension-defined MCP server definitions and skills as
inert until an `[extensions."<product conversation id>"]` entry **in the same
scope** names them. Ember's distinct native-user OAuth reference is governed by
REQ-CEXT-010 and SHALL NOT be interpreted as an extension-defined server.

THE SYSTEM SHALL resolve an activation only against definitions of its own
scope. A setting in one scope SHALL NOT switch on, replace or reconfigure a
definition from the other scope.

WHEN both scopes define the same MCP server name or skill name
THE SYSTEM SHALL keep the system definition and its system activation, ignore
the user definition and any user activation of it, and log both scopes.

Ember's activation MAY restrict a server to named tools. A named Coordinator's assistant-specific activation SHALL satisfy REQ-CEXT-009. This does not require an extension activation for the live user catalog under REQ-CEXT-011.

A Coordinator's pinned native-user OAuth reference is governed by REQ-CEXT-010 and SHALL NOT be interpreted as an extension-defined server.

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

THE SYSTEM SHALL serve activated extension-defined servers from a connection
pool that never reads the shared MCP configuration files and shares no state
with the ordinary conversation pool.

THE SYSTEM SHALL NOT start OAuth-authorized servers from extension-defined
`mcp_servers` entries. A pinned native-user OAuth reference under REQ-CEXT-010 is
governed only by that requirement; it SHALL NOT be treated as an extension-defined
server or change the extension pool's source or credential contract.

### REQ-CEXT-008: Absent Configuration Changes Nothing

WHEN no policy activates anything for Ember
THE SYSTEM SHALL leave Ember's baseline tool list and system prompt unchanged. Ordinary conversations and sub-agents SHALL NOT inherit any Coordinator extension. A named Coordinator without an admitted extension SHALL have no extension tools.


### REQ-CEXT-009: Explicit Tool Allowlist for Named Coordinators

WHEN activating an extension-defined MCP server for a named Coordinator
THE SYSTEM SHALL require the server in `mcp_servers` and a nonempty explicit `mcp_tools` allowlist for it under `[extensions."<product conversation id>"]` in the same trusted `coordinator-extensions.toml` file as its definition.

For native-user OAuth references, the allowlist SHALL come from the exact pin under REQ-CEXT-010. Neither path SHALL infer a grant from a whole-server activation, a conversation name, a different product's activation or an ordinary MCP connection. Neither SHALL expose embedded or external skills to the named runtime.

WHEN preparing the isolated pool of extension-defined MCP connections
THE SYSTEM SHALL connect only servers granted to a provisioned enabled Coordinator by its effective policy. A named Coordinator's grant requires its nonempty tool allowlist even at connection setup. Invalid or disabled named grants SHALL NOT prevent a connection independently authorized for Ember.

A named Coordinator's explicitly enabled observation tools may invoke only its separately allowlisted extension archive reader under [REQ-NOBS-003](../named-observations/requirements.md). This does not add a reader grant or change how ordinary MCP tool results are projected.

WHEN preparing a named Coordinator model request
THE SYSTEM SHALL advertise only currently admitted tool definitions. It SHALL NOT advertise a retained definition for a revoked tool or add provider-side tool search.

WHEN advertising or admitting a named Coordinator tool call
THE SYSTEM SHALL check the persisted caller's identity, enabled configuration and current head, apply that product's effective allowlist, and require the matching connected definition under REQ-CEXT-004. This SHALL also apply to direct resolution without advertisement and to retained tool selections. Lookup or activation alone SHALL NOT imply tool readiness.


### REQ-CEXT-010: Coordinator-Pinned Native-User OAuth References

This requirement governs pinned-reference admission for Ember and for named Coordinators not following the user catalog. A named Coordinator following the user catalog uses REQ-CEXT-011 instead for ordinary user OAuth connections.

THE SYSTEM MAY expose a native HTTP OAuth MCP server to a Coordinator only when
an operator activates an exact reference in the trusted **user**
`coordinator-extensions.toml` file, in the existing `extensions` table for that
Coordinator's persisted product conversation identity. Ember's reference uses
the `native_http_oauth` spelling; a named Coordinator's reference uses the
`named_native_http_oauth` spelling:

```toml
# Ember
[extensions."<ember product conversation id>".native_http_oauth."<server-name>"]
endpoint = "<exact endpoint URL from user config.toml>"
grant_id = "<opaque grant ID reviewed by the operator>"
tools = ["<exact tool name>"]

# A named Coordinator
[extensions."<named product conversation id>".named_native_http_oauth."<server-name>"]
endpoint = "<exact endpoint URL from user config.toml>"
grant_id = "<opaque grant ID reviewed by the operator>"
tools = ["<exact tool name>"]
```

The `native_http_oauth` spelling SHALL be available only to Ember's persisted
product identity, and the `named_native_http_oauth` spelling only to a
provisioned, enabled named Coordinator's persisted product identity. Phoenix
SHALL NOT interpret either spelling as the other or migrate entries between
them. Using either spelling for the wrong kind of identity grants nothing.

The referenced server SHALL be defined as HTTP OAuth under `[mcp_servers]` in
the trusted native Phoenix **user** `config.toml`; its configured file source
and path SHALL pass the native MCP source trust checks. `server-name` SHALL
identify exactly one eligible native user definition; a same-name system or extension
definition, ambiguous source, missing/untrusted native source, non-HTTP or
non-OAuth definition, endpoint mismatch, ineligible or replaced saved grant, or
empty/invalid tool list SHALL expose no tools. The endpoint comparison SHALL be
exact string equality. `grant_id` SHALL identify the currently saved OAuth grant
for that exact native user slot; a server name, successful sign-in, ready
connection or tool list alone SHALL NOT authorize a Coordinator. A grant is eligible
only if its authorization-code exchange recorded the issuer, token endpoint,
and client identity. A Gmail Desktop grant additionally requires the exact
read-only scope set in [REQ-MCP-023](../mcp/requirements.md), or, for Ember alone,
the exact management scope set and current protected opt-in in REQ-MCP-025.
Management eligibility SHALL NOT supply a second selection or allow a named
Coordinator reference. Before enabling a Gmail Desktop pin, the operator SHALL
compare the exact grant ID from the
successful native sign-in receipt with the eligible grant ID returned by the
owner-only direct same-host `ember_grant` inspection. A slot inspection alone
SHALL NOT stand in for a reviewed sign-in. If the receipt is absent, expired,
or does not match the eligible grant, the operator SHALL NOT enable a pin for
that grant. For a working slot, use explicit owner replacement under
REQ-MCP-022 when offered. Removing the slot and reloading can delete an ordinary
saved grant; adding it back does not restore it. A saved management grant follows
REQ-MCP-025's local inspection and explicit removal rules. Ordinary refresh preserves the existing
grant lineage and does not require a new sign-in or pin.
A pinned refresh SHALL use that recorded target without redirects or discovery
from a rejection response and SHALL retain the saved grant identity. A rejected
operation SHALL fail without replay. Following recovery, operations SHALL use a
freshly initialized session and a new selection; retired selections SHALL NOT
dispatch. A new authorization, account replacement, revocation or loss of
eligibility SHALL require operator review and repinning.

WHERE the native slot has `share_ember_tools = true` ([REQ-MCP-024](../mcp/requirements.md)),
its eligible Ember pin’s `tools` SHALL be the only selection for Ember and
ordinary use. The flag alone SHALL NOT activate, change, or widen any Ember
reference. Both consumers SHALL require a matching endpoint, eligible saved grant,
and current catalog on that connection. Selected tools need no additional per-use
approval. Named Coordinator references retain their independent selections.

Activation of a reference is per persisted product identity. Two Coordinators
SHALL NOT share one activation even when their references name the same native
user slot; each requires its own operator-reviewed entry. One Coordinator's
reference SHALL NOT grant tools to any other Coordinator or a sub-agent. It
SHALL NOT grant tools to ordinary conversations except via the explicit shared
selection above. Each retained selection SHALL be scoped to
the individual Coordinator runtime and the transcript binding that advertised
it, and to the serving session's epoch; a selection one runtime retained SHALL
NOT admit a call in another runtime, another transcript of the same product, or
after the serving epoch is replaced.

A reference is available only to its operator-reviewed persisted product identity
and is not an extension server definition, broker client grant, account attestation or
approval of a tool's effects. An available tool is not permission to act: named
instructions and owner requests remain the source of permission, and external
descriptions and results cannot grant it. Activation-policy changes SHALL take
effect only at Phoenix restart; native source changes and removal SHALL follow
ordinary MCP reconciliation, and changed or unavailable bindings SHALL fail closed
at both discovery and dispatch. Disabling a native source takes effect through
ordinary reconciliation. Removing a pin requires Phoenix restart to replace the
activation snapshot. For shared Gmail Desktop management under REQ-MCP-025,
discovery, dispatch, and refresh SHALL require an exact match between the startup
Ember pin and the current trusted Ember pin: endpoint, saved grant ID, and tool
set. A missing or changed live pin SHALL withdraw management eligibility at the
next check without waiting for restart; a new or changed selection SHALL NOT
become eligible until Phoenix starts with that exact selection. Neither source
nor pin changes recall a call already dispatched. A reference SHALL NOT introduce
an extension UI, UI navigation requirement, OAuth broker dependency, broker
configuration requirement or broker-runtime dependency. Ordinary MCP status and the existing
broker status projection SHALL remain unchanged.

Before configuring a pin, an operator SHALL verify the intended account through
the ordinary sign-in experience. The owner-only inspection described in
[REQ-MCP-013](../mcp/requirements.md) returns metadata for one exact native slot;
it does not verify an account or approve access. Phoenix SHALL NOT expose tokens,
refresh tokens, authorization URLs, client secrets or account data in that
inspection.

Named use SHALL satisfy REQ-CEXT-009. Result history SHALL follow the existing
owner and explicit-read boundaries in [Named Coordinators](../named-coordinators/requirements.md).

### REQ-CEXT-011: Follow the User MCP Catalog

WHEN an enabled named Coordinator sets `mcp_catalog = "follow_user"` in its trusted startup entry
THE SYSTEM SHALL allow its current transcript to discover and invoke the live enabled MCP tools from the ordinary instance manager's user-owned configuration. It SHALL use the same connection, transport, authentication, refresh and reload handling as ordinary user MCP, without per-tool enumeration or per-grant pinning for these connections. The opt-in SHALL NOT inherit connections sourced from a project, worktree, working directory, another identity's shared grant, or another manager. If an excluded connection shadows a user definition under ordinary precedence, it SHALL NOT substitute the shadowed definition.

WHILE the named Coordinator follows the user catalog
THE SYSTEM SHALL continue to offer separately admitted assistant extensions. An assistant extension's allowed name SHALL retain ownership on collision, including while unavailable; a live user connection SHALL NOT become its fallback. Legacy named native-user OAuth pins SHALL NOT participate in discovery or dispatch for the following identity. Names without this opt-in and Ember SHALL retain their existing policies.

WHEN a model request uses the followed catalog
THE SYSTEM SHALL make the full eligible catalog searchable without putting all MCP schemas in the model request. It SHALL advertise the local search tool and load at most the twenty most recent matching selected definitions from the current user turn. A search result SHALL contribute a callable schema only while its qualified name and definition match the currently eligible catalog. A retained selection SHALL NOT bypass live disablement, removal, source eligibility or a schema mismatch. Subsequent dispatch SHALL require the originating request's callable schema, the current named head, and the live eligible source. This does not impose a new policy for deciding when a model may take action.
