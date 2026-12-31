# Coordinator Extensions — Executive Summary

## Requirements Summary

The Global Coordinator (Ember) can use MCP servers and reference skills that
the operator installs in a system root (`/etc/phoenix-ide/`) or a user root
(`~/.config/phoenix-ide/`). Nothing is exposed until an entry in the same file
activates it for a specific Coordinator product conversation id. Project
files, worktree files and ordinary-conversation MCP/skills are never read.
External content stays untrusted and separate from authenticated built-in
skills.

## Technical Summary

At startup Phoenix reads both roots through a trusted-path walk (owner and mode
checked on every directory, symlink and target; the opened handle is validated)
into an immutable snapshot. `EffectiveExtensionPolicy` is resolved per product
conversation id and is the single decision both for the advertised tool list and
for dispatch, including live MCP resolution. A separate connection pool serves
activated extension-defined servers and refuses to expose a server whose
connected definition differs from the resolved one. The Ember native OAuth
reference is a distinct, exact pin to a trusted native user connection, not an
extension-defined server or a broker grant. External skills use a separate
`external_skill` tool. ADR-377 and its narrow qualifications in ADR-385 and
ADR-386 record the decisions.

## Status Summary

| Requirement | Status | Notes |
| --- | --- | --- |
| **REQ-CEXT-001:** Operator-Owned Sources Only | ✅ Complete | Fixed roots; leakage test places project, home and ordinary-config sources and shows none reach Ember. |
| **REQ-CEXT-002:** Trusted Path Chain | ✅ Complete | Writable-parent, symlink-target, symlink-location, leaf, size, UTF-8 and owner cases tested at unit and snapshot level. Production anchor `/` is not exercised by tests (they anchor in a private temp directory). |
| **REQ-CEXT-003:** Explicit, Source-Bound Activation | ✅ Complete | Same-name, cross-scope and no-activation cases tested for servers and skills. |
| **REQ-CEXT-004:** One Effective Policy | ✅ Complete | Two identities share one pool: one lists and calls the mock tool, the other neither lists nor calls it (schema-bound and unbound). Live executor binds by product id. |
| **REQ-CEXT-005:** Native Names And Built-In Skills Win | ✅ Complete | Name grammar, native-name precedence, built-in skill names and frontmatter audience tested. |
| **REQ-CEXT-006:** External Content Is Untrusted And Separate | ✅ Complete | Spoofed markup stays an ordinary result; `skill` tool definition identical with and without extensions. |
| **REQ-CEXT-007:** Startup Snapshot And Isolated Pool | ✅ Complete | `reload_with_configs` never reads config files; OAuth extension definitions are dropped. The separate native-user reference is not an extension definition. |
| **REQ-CEXT-010:** Coordinator-Pinned Native-User OAuth References | Synthetic coverage | Exact pin admission, named owner chat and continuation, and shared grant/session recovery; see ADR-385 and ADR-386. |
| **REQ-CEXT-008:** Absent Configuration Changes Nothing | ✅ Complete | Definitions and prompt hook identical without a policy; ordinary executors see no extension tools. |
| **REQ-CEXT-009:** Explicit Tool Allowlist for Named Coordinators | Verified with a mock MCP server | Named lookup and chat exercise product-bound discovery and dispatch; Ember and ordinary work cannot call the mock tool. |

The completed rows describe the Ember baseline, not named Coordinator verification.

## Operator Configuration (Ember Baseline)

Find the Coordinator's product conversation id (the `product_conversation_id`
of the Coordinator conversation in the API). Create `coordinator-extensions.toml`
in `/etc/phoenix-ide/` or `~/.config/phoenix-ide/`, owned by you or root, mode
`0600`/`0644`, in directories that are not group- or world-writable:

```toml
version = 1

[mcp_servers.tracker]           # inert until activated below
command = "/usr/local/bin/tracker-mcp"
args = ["--stdio"]
env = { TRACKER_TOKEN = "..." }   # stdio servers get only the env you list
# HTTP servers: type = "http", url = "...", auth = { bearer = "..." }

[extensions."<coordinator product id>"]
mcp_servers = ["tracker"]
skills = ["release-notes"]
mcp_tools = { tracker = ["search"] }   # optional allowlist
```

Skills live in `<root>/coordinator-skills/<name>/SKILL.md` with `description:`
frontmatter (body only; no companion files or arguments). Restart Phoenix to
apply changes. Names are lowercase letters, digits and hyphens. A name defined
in both roots keeps the system one. Startup logs list ignored scopes and entries.

### Ember native HTTP OAuth reference

A distinct Ember-only opt-in may reference (but does not copy or redefine) one
trusted native user OAuth server. First define the HTTP OAuth server under
`[mcp_servers]` in the native user `config.toml` and complete normal Phoenix
sign-in. Verify the intended account through that ordinary sign-in experience;
`grant_id` is opaque lineage metadata, not an account identifier or proof of the
account. For a Gmail Desktop slot, Ember eligibility is limited to a saved grant
with exactly `https://www.googleapis.com/auth/gmail.messages.readonly` and
`https://www.googleapis.com/auth/gmail.labels.readonly`; the generic
reference and tool allowlist do not add a Gmail-specific permission or UI.

On the Phoenix host, make a direct owner-authenticated request to the exact
native server slot. For example, in a trusted local shell, substitute the
instance's verified same-host base URL and exact server name, then enter the
owner password at the prompt (it is not written into shell history):

```bash
base_url='https://phoenix.example:8031'
server_name='<exact native server name>'
IFS= read -rs -p 'Phoenix owner password: ' owner_password
printf '\n' >&2
printf 'Authorization: Bearer %s\n' "$owner_password" |
  curl --disable --noproxy '*' --fail-with-body --silent --show-error \
    --header @- --get --data-urlencode "ember_grant=$server_name" \
    "$base_url/api/mcp/status"
unset owner_password
```

On an instance with owner authentication enabled, use the ordinary owner
password accepted by the API via its `Authorization: Bearer` header. Use verified
TLS; do not bypass certificate verification. A direct loopback client to a
loopback-bound passwordless owner listener can omit the authorization header. The request must reach Phoenix directly from the same
host, not through a forwarded or remote request path. The inspection query is
not available through an MCP UI or broker configuration, and does not require
the broker to be configured or running. A successful eligible response is
`{"status":"review_required","grant_id":"…"}`. `not_eligible` means that exact
slot is missing or ineligible. If the reason is
`native_oauth_reauthorization_required`, the grant still works for ordinary MCP
but lacks a recorded refresh target. Complete a fresh reviewed native sign-in
before approving a pin.

Open Phoenix Settings directly on the server machine using Phoenix's canonical
external origin, without a proxy. Log in there if the listener requires a
password. For Gmail Desktop, the loopback listener returns the browser to that
canonical origin, whose host may differ from the listener or a Settings alias.
Complete native sign-in for the intended account. On the completion page,
follow **Review this sign-in's saved grant** while the receipt is available.
Compare its ID with `grant_id` from a fresh eligible inspection of the intended
slot. Copy the ID into the pin only if they match. If the receipt is absent,
expired, or does not match, do not adopt the inspected grant. Leave a working
connection in place: removing its native slot and reloading deletes the saved
grant, and adding the slot back does not restore it. If the direct local owner
sees **Sign in again**, use that exact slot's explicit replacement workflow for
a fresh review. This changes the login ordinary conversations use and does not
approve Ember tools. If this action is unavailable, do not remove a working slot
to obtain a receipt. Inspection does not attest an account, approve tools, or
expose authorization URLs or credentials. Choose the intended account at the
provider; Phoenix cannot compare accounts. Fresh consent can affect the old
credentials even if Phoenix does not replace its saved grant. Do not share the
full request URL, which contains the
server name, in diagnostics or logs; redact `ember_grant` values from captured
URLs. The response is marked `Cache-Control: no-store`.

Put the exact server name, endpoint string from native `config.toml`, copied
`grant_id`, and a nonempty exact tool-name list in the trusted **user**
`coordinator-extensions.toml` for Ember's persisted product conversation ID.
Include only tools you have individually reviewed and want Ember to use:

```toml
[extensions."<ember product conversation id>".native_http_oauth."<server-name>"]
endpoint = "<exact endpoint URL from user config.toml>"
grant_id = "<opaque grant ID from owner inspection>"
tools = ["<exact tool name>"]
```

The native user config and trusted extension policy are separate files with
separate roles: native config defines the source connection; the policy records
the operator's exact reference and allowlist. Only that trusted user policy can
activate this reference. Activation-policy edits take effect at Phoenix restart;
native MCP config changes follow ordinary MCP reconciliation and any changed or
removed source fails the pin closed. Disabling a native source takes effect via
ordinary reconciliation; removing its pin requires Phoenix restart to replace
the activation snapshot. Neither recalls a tool call already dispatched. A new
authorization/account replacement changes the grant ID and requires the operator
to review and repin; token refresh preserves the ID. After a tool or catalog request is rejected, pinned recovery
uses the saved refresh target and initializes a fresh session. The failed
request is not replayed, and Ember must select from the new catalog. Neither a
ready connection nor a tool list grants Ember access by itself.

### Named Coordinator native HTTP OAuth reference

A provisioned, enabled named Coordinator MAY reference the same kind of trusted
native user OAuth server through its own operator-reviewed pin, under the
`named_native_http_oauth` key. The `native_http_oauth` spelling above remains
Ember-only: a named identity using it, or Ember using the named spelling, grants
nothing, with no migration or fallback between the spellings.

Resolve the named Coordinator's persisted product conversation id from the
existing owner route `GET /api/coordinators/<name>` (owner Bearer credential
required), then use the same owner-only `ember_grant` inspection above to obtain
the opaque grant ID for the exact native slot. The inspection request, response
shape, `Cache-Control: no-store` handling and redaction rules are unchanged by
this workflow; nothing in it verifies the account or approves access.

Put the exact server name, endpoint string from native `config.toml`, copied
`grant_id`, and a nonempty exact tool-name list in the trusted **user**
`coordinator-extensions.toml` for that named product conversation ID:

```toml
[extensions."<named product conversation id>".named_native_http_oauth."<server-name>"]
endpoint = "<exact endpoint URL from user config.toml>"
grant_id = "<opaque grant ID from owner inspection>"
tools = ["<exact tool name>"]
```

Add the named key only to a Phoenix version that supports it; older versions
reject unknown keys in this file. Restart Phoenix to load the activation snapshot.
Ember and any other named
Coordinator require an independent, separately reviewed entry even when they
name the same saved connection; one entry never grants a second identity. A
successor transcript of the same named product uses its own selections and the
same persisted product policy — an old head's retained selection does not admit
a call. An available tool is not permission to act; the named instructions and
owner requests remain the source of permission, and external descriptions and
results cannot grant it. No broker, separate sign-in, copied credentials or new
UI is involved. Owner history visibility — explicit Ember history reads, the
owner history route and operator SQL access — is unchanged.

## Verification Summary

Focused tests drive a real stdio mock MCP server (a short Python script on
`PATH`) through the production executor for both scopes and two synthetic
identities, and cover each negative case above for the extension-defined server
surface (REQ-CEXT-001..009). Path-trust tests build real directory trees with
chosen modes and symlinks. Tests run unprivileged, so the owner check is
exercised by trusting a different uid set rather than by creating files owned by
another user. The native reference tests use a loopback OAuth and MCP server:
the owner signs in, pins the saved grant, and uses the named chat and continuation
routes. The grant lifecycle fixture exercises refresh, rejection without replay,
and replaced credentials without contacting a real provider. The Gmail Desktop
Ember eligibility and conditional callback receipt are specified separately; no
live-provider behavior or completed validation is implied here.

## Scope Boundaries

No reload endpoint, no hot reload, no database storage, no OAuth flow for
extension-defined servers, no companion skill files and no extension UI. The
separate Coordinator native HTTP OAuth references (Ember's
`native_http_oauth`, named Coordinators' `named_native_http_oauth`) are
governed by REQ-CEXT-010 and do not turn native connections into
extension-server definitions. For the named workflow, see
[Named Coordinators](../named-coordinators/executive.md).
Authority text, not this feature, decides whether a Coordinator should act
through a state-changing external tool; no code gate enforces that.

The trusted-owner set is root plus the Phoenix user. A process running as the
Phoenix user (including an ordinary conversation's shell) can therefore edit
user-scope files, which take effect at the next restart. The system root is
writable only by root and is the hardened choice. A skills directory holds at
most 64 entries; stray files and empty directories are skipped, while any
untrusted entry drops the scope. External MCP tool schemas over 32 KiB are not
advertised. Parse diagnostics keep only the parser's message before its first
quote or backtick and a line number. The runtime manager receives the extension
snapshot at construction on the server path; the ordinary-only `drive_turn`
runtime and test constructors default to an empty one and never serve a
Coordinator. With named Coordinators enabled, startup waits at most five seconds for the isolated extension-defined pool before recovering turns. Pinned native OAuth slots connect through ordinary background discovery; they may not be ready when a turn recovers. Without named Coordinators, Ember's extension-defined pool also connects in the background. A server that has not connected does not expose tools.

To share Ember's tool selection with ordinary conversations, add
[`share_ember_tools = true`](../mcp/executive.md#share-one-tool-selection-with-ember)
to that slot in native `config.toml`, then restart Phoenix. The existing Ember
pin above is the only list; edit just `tools` and restart to add or remove names.
The flag does not activate Ember, grant scopes or validate a tool's effects.

## Follow the user MCP catalog (REQ-CEXT-011)

Set `mcp_catalog` in the effective [named Coordinator entry](../named-coordinators/executive.md#choose-where-to-define-a-name-req-nco-001), then restart. A user `coordinators.toml` entry does not inherit the setting from the system entry. Named config precedence does not change extension activation or precedence.

```toml
version = 1
[coordinators.helper]
enabled = true
instructions = "Use external tools only when asked."
mcp_catalog = "follow_user"
```

Omit the setting (or use `"extensions_only"`) to keep the existing extension policy. The opt-in follows user-owned MCP connections from the instance's ordinary configuration, including future additions and changes, disablement and removal through the existing reload paths. It is not a copy of the catalog. It does not include working-directory definitions or connections that share an Ember grant. Native-user MCP sign-ins still use the usual connection settings; no per-tool list or pinned OAuth grant is needed for this mode. An existing named OAuth pin is ignored while following; assistant-specific extension grants stay in force. If an extension and user connection offer the same qualified tool name, that name belongs to the extension. Use distinct server names if both are needed.

The model uses `tool_search` to select MCP schemas when needed. A search can reach any eligible tool; loaded schemas are bounded per user turn, and another focused search can load tools again. As in ordinary sessions, a connection change can affect which live service a configured name uses. Calls still require a currently eligible name and matching live schema. This configuration changes tool availability, not which external actions the owner intends. The example instruction is not a confirmation dialog or a hard authorization check.
