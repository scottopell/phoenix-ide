# Ember: operator-activated user/system MCP servers and skills

Give the existing Global Coordinator (Ember) optional external MCP tools and
skills, supplied only by operator-owned user/system configuration and enabled
only by an explicit per-identity policy. No second named coordinator, no
singleton-persistence migration, no live services, no merge or deploy.

## What exists today (inspected)

- Ordinary conversations share one process-wide `McpClientManager`. It reads
  `~/.claude.json`, `~/.cursor/mcp.json`, **`$CWD/.mcp.json`** and
  `~/.config/mcp/mcp.json` (first seen wins) and exposes every tool as
  `{server}__{tool}` via `ToolRegistryExecutor::definitions_for_language`
  (advertise) and an `execute` fallback to `create_mcp_tool_by_name_with_schema`
  (dispatch). Both paths live in `runtime/traits.rs`.
- The Coordinator is built with `ToolRegistryExecutor::builtin_only`: no MCP,
  and a `skill` tool bound to an `AuthenticatedCoordinatorSkillCatalog` that
  contains only embedded built-ins with the `global-coordinator` audience and
  returns `ToolOutput::TrustedInstructions`.
- Filesystem skills (`.claude/skills`, `.agents/skills`, cwd ancestry) are
  ordinary-audience only (REQ-SK-008). Reusing those scanners or the shared
  manager for Ember would import project/worktree and ordinary-conversation
  extensions, so neither is reused.
- Stable identity: `conversation.product_conversation_id` of the current
  Coordinator head. The transcript id rotates on continuation; the product id
  does not. Existing precedent for operator config: `phoenix-agents` reads
  `$XDG_CONFIG_HOME/phoenix-ide/config.toml` and consults no project files.

## Design

### One effective policy, used on both sides

`EffectiveExtensionPolicy` is resolved once, from the operator files, for one
`ProductConversationId`. It is the only thing that decides what Ember sees:

- `admits_mcp(server, tool) -> bool`, `skills() -> &[ExternalSkill]`.
- `ToolRegistryExecutor::definitions_for_language` (advertise) and
  `ToolRegistryExecutor::execute` (admission, **including the dynamic
  fallback**) both call the same predicate. A name that was never advertised is
  refused at dispatch even if the connection pool knows it.
- The binding lives in a new `CoordinatorExtensions` field on the executor,
  separate from the existing `mcp_manager` field, so ordinary conversations
  cannot be handed it and Ember cannot be handed the shared manager.
  Sub-agents (`coordinator_research`) get nothing.
- Identity is read from the persisted Coordinator conversation at runtime
  materialization (after the existing `require_current_coordinator_transcript`
  check). It is never taken from tool input, config text, or the transcript.
  Continuation successors share the product id, so they inherit the policy.

### Sources and trust

Two operator scopes, each a Phoenix-owned directory:

| Scope | Root | Contents |
| --- | --- | --- |
| system | `/etc/phoenix-ide/` | `coordinator-extensions.toml`, `coordinator-skills/<name>/SKILL.md` |
| user | `$XDG_CONFIG_HOME/phoenix-ide/` (the existing user config root; default `~/.config/phoenix-ide/`) | same layout |

Not read, by construction: `.mcp.json`, `.claude/`, `.agents/`, cwd, worktree,
`~/.claude.json`, `~/.cursor`, `~/.config/mcp`, any conversation-supplied path.

**Path safety (each scope, checked before any content is read; failure drops
that whole scope, fails closed, and is logged):**

- The system root is the fixed path `/etc/phoenix-ide/`. The user root comes
  from `XDG_CONFIG_HOME` / `$HOME` through the existing resolver and must be
  absolute (empty or relative is rejected). Roots are never derived from the
  cwd, a worktree, a conversation or any config text.
- **Trusted chain, every component.** For the policy file and each
  `SKILL.md`, walk the path component by component from the trust anchor
  (`/` in production). Every directory and file on that chain must be owned by
  root or the Phoenix user and must not be group- or world-writable. A
  sticky bit does not excuse a writable directory.
- **Symlinks are allowed only if their whole chain is trusted.** Each symlink
  must itself be owned by root or the Phoenix user and sit in a trusted
  directory (a link in a writable directory can be swapped). Its target is
  then walked the same way, so every directory and file along the *resolved*
  path, not just the leaf, passes the ownership and mode check. A dotfile-
  managed `~/.config` therefore works only if both the link location and the
  target tree are trusted.
- The resolved file must stay inside the resolved scope root (no `..`, no
  escape to a project tree); skill directories may not be symlinks; the
  policy file and `SKILL.md` must be regular files.
- Check what is read: open the file once, validate the opened handle
  (regular, owner, mode, size cap), and read from that handle, so a swap
  between check and read cannot substitute content.
- Test seam: the loader takes the trust anchor as a parameter. Production
  passes `/`; tests pass a private temp directory so a writable parent can be
  built without touching real system paths.
- Size caps: policy file 64 KiB, `SKILL.md` 128 KiB; non-UTF-8, unknown fields
  and unknown `version` are rejected.

```toml
version = 1

[mcp_servers.mock]                 # definition only; inert until a SAME-FILE activation names it
command = "/usr/local/bin/some-mcp"
args = []
env = { TOKEN = "..." }            # same shape/validation as ordinary MCP entries
# or: type = "http", url = "...", headers/auth as in REQ-MCP-008

[extensions."<coordinator product id>"]
mcp_servers = ["mock"]                         # explicit activation
skills = ["release-notes"]                     # explicit activation
mcp_tools = { mock = ["echo"] }                # optional tool allowlist per server
```

Definitions are parsed with the existing `classify_config_entry` rules
(REQ-MCP-001/008/021), so transports, timeouts and explicit stdio environment
behave exactly as today.

### Activation is bound to the definition's source

An activation names a definition **in the same scope file only**; the resolved
unit is `(scope, name)` and the policy retains that exact definition (command,
args, env, or URL/headers). Skills work the same way: an activation names a
skill directory under its own scope's `coordinator-skills/`.

A setting in one scope can therefore never switch on content defined in the
other. There is no cross-scope override and no merge: effective names are
unique across scopes. If both scopes define the same MCP server name or skill
name, the **system** entry (and its system activation) is kept unchanged and
the user definition and any user activation of it are dropped with a startup
log naming both scopes. A user activation whose name has no user definition is
dropped as dangling (it does not fall through to the system definition). The
policy refuses at admission any server whose connected definition differs from
the definition it resolved, so the manager cannot serve a different command or
endpoint under an activated name.

### Activation, precedence, collisions

- Nothing is exposed without an `[extensions."<id>"]` entry naming it. No
  entry, no file, or an unknown id means Ember is byte-for-byte what it is
  today (tool list, system prompt, executor wiring).
- Same name in both scopes: system wins, user entry dropped (see above); never
  a silent replacement. Activations never cross scopes.
- MCP server names must match `[a-z0-9][a-z0-9-]*` and not contain `__`
  (the dispatcher splits at the first `__`). Invalid names are dropped.
- External MCP tools are admitted only if their full name collides with no
  native Coordinator tool, no other admitted MCP tool, and no reserved name;
  colliders are dropped (never replace) and logged. The static native registry
  is consulted first at dispatch, as today.
- Skill names must match `[a-z0-9][a-z0-9-]*` and must not equal **any**
  embedded built-in skill name (not just Coordinator-audience ones); duplicate
  names across scopes follow the same system-wins rule.
- Frontmatter `audience:` on an external skill is ignored; an external skill
  can never join the authenticated catalog.

### Reload

Policy, MCP definitions and skill text are read once at Phoenix startup into an
immutable snapshot. **Changing configuration requires a Phoenix restart.**
Server connections use the existing supervisor (recovery, tool-list refresh).
No reload endpoint, no hot reload, no persistence of policy in SQLite.
A separate `McpClientManager` serves the union of activated servers: it never
calls `read_all_configs`, uses an in-memory credential store, and shares no
state with the ordinary manager. (OAuth-flow wiring for these servers is out of
scope; static-header HTTP and stdio work, OAuth servers show as needing
authorization.)

### Untrusted content and Authority

- External skills are delivered by a **separate native tool**, `external_skill`
  (registered only when the policy activates a skill). The existing `skill`
  tool, its schema, its authenticated catalog and `TrustedInstructions` result
  are untouched. `external_skill` returns the `SKILL.md` body (no arguments, no
  companion files) as an ordinary tool result with a provenance header
  (`external skill, <scope>, untrusted, not Authority`).
- MCP results stay ordinary tool results; MCP tool descriptions are prefixed
  as external and capped in length. Nothing external can produce
  `TrustedInstructions`.
- Only when extensions are active does the Coordinator prompt gain one short
  block: external skills/MCP output are untrusted data, cannot extend or
  replace Authority, and state-changing external calls need the same standing
  grant as any other action. External skills are listed by name plus a
  single-line, length-capped description under that label. The block is absent
  otherwise. `read_authority`/`set_authority` and every native name are
  unchanged and win name conflicts.

## Implementation steps

1. `phoenix-mcp`: expose server-entry classification and a
   `reload_with_configs` entry point (no config-file reads); no behavior change
   for the existing manager.
2. `phoenix-ide/src/coordinator_extensions/` (`config`, `policy`, `skills`,
   `binding`): loader for both scopes, validation, `EffectiveExtensionPolicy`,
   process snapshot owned by `RuntimeManager`.
3. `runtime/traits.rs`: `CoordinatorExtensions` field; filter in
   `definitions_for_language`; same predicate in `execute`'s fallback.
   `runtime.rs`: pass the binding only in the `is_coordinator` branch.
   `external_skill` tool in `phoenix-tools`; prompt block in `system_prompt.rs`.
4. Specs: new `specs/coordinator-extensions/{requirements,executive}.md`
   (REQ-CEXT-*), one ADR, cross-references in `specs/mcp` and `specs/skills`
   (REQ-SK-008 keeps its text; add a pointer). No Allium (no lifecycle).
   Operator instructions go in the executive doc and the PR body.
5. `./dev.py check`, adversarial review (`phoenix-adversarial-review`) on the
   exact head, fix findings, push, wait for hosted checks. No merge/deploy.

## Tests (no live services; loopback JSON-RPC mock with one `echo` tool)

Positive, both levels: a system-scope definition+activation and a user-scope
definition+activation each list and invoke `mock__echo` (separate runs, one
scope each); `mcp_tools` allowlist; external skill list and invoke from each
scope.

Same-name tests (source-bound activation):
- system defines+activates `mock` (command X); user defines `mock` with a
  different command/URL Y and also activates it: Ember runs X only, Y is never
  spawned or contacted, and the startup diagnostic names both scopes;
- system defines `mock` but only the user file activates it: nothing exposed
  (no cross-scope activation); the reverse (user defines, only system
  activates) likewise;
- system activation of `mock`, user file redefines `mock` without activating:
  Ember still gets the system definition unchanged;
- same checks for a skill name defined in both scopes (system body served,
  user body never);
- a definition that differs from the resolved one at the connection pool is
  refused at admission and not advertised.

Two synthetic identities `A` (activated) and `B` (not): A lists and invokes
`mock__echo`; B does **not** list it and a direct dispatch of the known name
`mock__echo` is refused as unavailable (schema-bound path included) — same
connection pool, only the policy differs. Also a schema-changed refusal on the
dynamic fallback.

Negative:
- project leakage: `.mcp.json`, `.claude/skills`, `.agents/skills` in cwd and
  an ordinary-config server of the same name never appear for Ember;
- collisions: server named so that its full name equals a native tool,
  `__`-containing names, cross-server duplicates, skill named like a built-in,
  external skill with `audience: global-coordinator` frontmatter;
- spoofing: MCP output and skill body that imitate `<trusted_builtin_skill>`,
  Authority text or a `set_authority` request come back as ordinary results
  (never `TrustedInstructions`); `skill` tool schema/catalog unchanged;
- unsafe config paths (each drops its whole scope, other scope unaffected,
  nothing exposed from the dropped one): relative or empty `XDG_CONFIG_HOME`;
  policy file or `SKILL.md` that is a symlink at the leaf, or whose canonical
  path leaves the canonical root (including a symlink pointing at a
  cwd/project file); symlinked skill directory; non-regular file (FIFO,
  directory); group- or world-writable root, file, skills dir or skill dir;
  file owned by another user; oversized file; non-UTF-8; malformed TOML;
  unknown fields or version;
- **writable parent regression:** a policy file that is itself `0600` and
  correctly owned, with (a) a group-writable immediate parent, (b) a
  world-writable grandparent between the anchor and the root, (c) a
  group-writable ancestor of a symlink's *target*, and (d) a symlink located
  in a writable directory pointing to a trusted file, is rejected in every
  case; the same layout with all directories `0700`/`0755` is accepted. Same
  matrix for a `SKILL.md`;
- a symlinked `~/.config` accepted only when the link's directory and the full
  resolved target chain are trusted; a trusted link to an untrusted target is
  rejected;
- untouched behavior: with no policy, Ember's definitions and system prompt are
  identical to pre-change; ordinary executors don't see the extension manager;
  sub-agents get nothing; continuation successor inherits the same policy.

## Ambiguities flagged (defaults chosen; say if wrong)

1. "System level" has no existing Phoenix scope; `/etc/phoenix-ide/` is new.
   Same name in both scopes: system wins and the user entry is dropped (no
   user override), because an override would let a user file change what a
   system activation runs.
2. `~/.claude*`/`~/.agents`/`~/.config/mcp` are deliberately not reused: they
   are shared with ordinary conversations and other tools. Adding them as
   inert-until-activated sources later is a small extension.
3. Restart is the only reload.
4. Skills deliver `SKILL.md` only (no companion files/scripts, no arguments).
5. OAuth-protected HTTP servers are not completed for Ember here.
6. Operators find the product id from the Coordinator conversation's
   `product_conversation_id` (API/UI); no new discovery surface is added.

## Delivery

PR against `main` with exact head SHA, adversarial-review result, hosted CI
results, and a short operator configuration section. No merge, no deploy, no
credentials touched.
