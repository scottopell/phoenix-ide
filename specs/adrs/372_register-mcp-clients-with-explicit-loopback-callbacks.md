# ADR-372: Register MCP clients with explicit loopback callbacks

- **Status:** Accepted
- **Date:** 2026-12-10
- **Affects:** REQ-MCP-010, REQ-MCP-020
- **Amends:** [ADR-251](251_explicit-loopback-oauth-callback-urls.md)

## Context

Some MCP authorization servers accept public client registrations but reject
Phoenix's usual HTTPS callback on localhost during authorization. Their local
clients can use an HTTP loopback redirect. ADR-251 limits the explicit callback
setting to preconfigured client identities.

## Decision

Let `oauth.callbackUrl` select the exact validated loopback URI independently
of client identity. When Phoenix needs to register a client, it sends that URI
to the registration endpoint. With dynamic registration and a loopback URL, a
cached client qualifies only if its recorded redirect URI matches exactly.
Use the existing listener and code exchange for both kinds of client. Keep
`oauth.callbackPort` as the legacy fixed-port setting for preconfigured clients.

## Consequences

A per-server setting enables native sign-in with a browser on the Phoenix host.
Phoenix retains one registration per authorization server and one OAuth token
store. Servers without an explicit callback continue using the canonical
Phoenix callback unless configured with the legacy fixed-port setting.
