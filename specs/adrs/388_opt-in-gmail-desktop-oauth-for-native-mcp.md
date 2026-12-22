# ADR-388: Opt in to Gmail Desktop OAuth for native MCP

- **Status:** Accepted for disabled-by-default implementation
- **Date:** 2026-12-21
- **Affects:** REQ-MCP-010, REQ-MCP-011, REQ-MCP-012, REQ-MCP-020, REQ-MCP-022

## Context

The Google Desktop client configured for Gmail MCP rejected code exchange when Phoenix supplied no client secret. Phoenix's native MCP config already supports public-client OAuth through the top-level per-server `oauth` table, but putting a secret there would place it in a generally readable configuration surface. Generic OAuth discovery and dynamic client registration are also inappropriate substitutes for a narrowly selected Google Desktop client.

The native TOML source is named `mcp_servers` (ADR-375), while existing JSON sources use their own `mcpServers` key. The established public-client path uses PKCE and honors explicit loopback callback settings. The new path must keep that behavior for the authorization round trip while introducing a local secret source that is never probed unless explicitly opted in.

## Options considered

1. **Store the secret in TOML, process environment, or a configurable path.** Rejected: these add secret representations or an operator-selected path surface instead of one protected local source.
2. **Infer the Gmail path from the endpoint or client identity.** Rejected: the exceptional credential handling must be explicit and must not change generic OAuth behavior.
3. **Add an explicit native-only boolean and one fixed protected sibling sidecar (chosen).** This narrows secret access to the opt-in, binds the sidecar to the resolved config location, and leaves other native and JSON MCP configurations on their existing OAuth paths.

## Decision

A native `[mcp_servers.<slot>.oauth]` table may opt in with `gmailDesktop = true` only when the same table has `requireSignIn = true`, an explicit `clientId`, and a valid explicit loopback `callbackUrl` or `callbackPort`. No other source, endpoint, server name, or discovered identity implies opt-in. The opt-in selects exactly resource `https://gmailmcp.googleapis.com/mcp/v1`, issuer `https://accounts.google.com`, and token endpoint `https://oauth2.googleapis.com/token`. The selected endpoints are exact: no redirects, alternate endpoint, discovery fallback, or DCR fallback is permitted.

The secret source is exactly `gmail-desktop-client.json`, a sibling of the resolved protected user `config.toml`. Use the native user-config resolver: an absolute `XDG_CONFIG_HOME`, the user's home configuration root when unset or empty, and rejection of a nonempty relative value. Read the sidecar only for the explicit opt-in. Its JSON must contain an `installed` object with `client_id` and `client_secret`, and `installed.client_id` must exactly match `oauth.clientId`. No inline secret, environment secret, or configurable path is accepted.

Before reading secret contents for use, the native config and sidecar must be singly linked regular files owned by the effective user, with mode `0600` or `0400`; no component of their paths may be a symbolic link or have unsafe ancestry. On macOS neither protected file nor any checked ancestor may have an extended ACL. This intentionally rejects a home directory with an ACL, even if both files have private modes. Missing, malformed, mismatched, or unsafe files fail the opted-in path without a weaker source or OAuth fallback.

The existing authorization-code flow, first-sign-in, PKCE, scope construction, and explicit loopback callback rules remain in force. In particular, an explicitly configured callback is used exactly and invalid callback settings fail rather than silently falling back. A stored grant from this path carries a nonsecret binding to its native slot's current config and the sidecar file revision used for authorization. Eligibility requires that binding to match the config and file revision observed for the attempt; this decision makes no promise about detecting changes while Phoenix is stopped.

Gmail Desktop grants are not eligible for the local MCP broker or Ember's native-user OAuth reference. `gmailDesktop = true` alone does not qualify or activate live tools. Without the opt-in, existing public-client and dynamic-registration behavior is unchanged.

## Consequences

- Operators have one explicit native TOML opt-in and one fixed, protected sibling file; an opted-in slot fails closed if the file is missing or unsafe.
- No Gmail Desktop secret is placed in ordinary MCP configuration or the process environment, and the sidecar is not read for non-opted configurations.
- Existing PKCE, scope, first-sign-in, and explicit callback behavior remains the OAuth contract; synthetic qualification of this code does not establish live interoperability.
- Gmail Desktop grants do not gain broker or Ember eligibility and are not tool qualification or activation.

## References

- [MCP requirements](../mcp/requirements.md), REQ-MCP-022
- [MCP lifecycle](../mcp/mcp.allium), `GmailDesktopGrantStaysBoundToOptedInNativeConfig`
- [ADR-375: Load MCP servers from the native user config](375_load-mcp-servers-from-native-user-config.md)
- [ADR-251: Explicit loopback OAuth callback URLs reuse the fixed-port listener](251_explicit-loopback-oauth-callback-urls.md)
- [ADR-385: Ember may reference a pinned native-user OAuth MCP connection](385_ember-may-reference-a-pinned-native-user-oauth-mcp.md)
