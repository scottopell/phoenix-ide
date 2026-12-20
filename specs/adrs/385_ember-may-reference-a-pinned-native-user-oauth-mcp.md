# ADR-385: Ember may reference a pinned native-user OAuth MCP connection

- **Status:** Accepted
- **Date:** 2026-12-19
- **Affects:** REQ-CEXT-007/010, REQ-MCP-013

## Context

ADR-377 keeps OAuth-authorized servers out of Coordinator extension-defined
servers and isolates their connection pool from ordinary MCP configuration.
Ember also needs a narrowly operator-controlled way to use an already configured
native user HTTP OAuth server, without copying its definition or credentials
into the extension policy. A server name or ready tool list is not an approval:
a saved slot may be replaced by a fresh authorization under the same name and
endpoint, while a refresh remains the same grant lineage.

## Options considered

- **Reject every OAuth connection for Ember.** This preserves ADR-377's simple
  boundary but prevents Ember from using an explicitly reviewed native connection.
- **Copy an OAuth definition or credentials into extension configuration.** This
  duplicates sources and credentials, weakens source identity, and creates a
  second authority over OAuth lifecycle.
- **Reference one exact native user slot with an operator-pinned saved grant and
  tool list (chosen).** The native user config remains the only definition and
  credential source. A metadata-only owner inspection provides the opaque grant
  identity for review; the extension policy records the exact endpoint, grant
  identity and tool allowlist.

## Decision

Ember may use a native user HTTP OAuth MCP connection only through the exact
`native_http_oauth` reference in its trusted user `coordinator-extensions.toml`
policy, scoped to Ember's persisted product conversation identity. The reference
binds the native user config server name, exact endpoint string, currently saved
opaque grant ID and a nonempty exact tool-name set. Source ambiguity, config or
endpoint substitution, unavailable or replaced grants, and missing or invalid
pins fail closed. Refresh preserves the saved grant ID; a new authorization
creates a new identity and requires operator review and repinning. The owner
status inspection is not account attestation or approval.

Eligibility requires the issuer, token endpoint and client ID recorded by the
saved grant's authorization-code exchange. A legacy grant without that record
remains usable by ordinary MCP but requires a fresh ordinary sign-in before
Ember can pin it. Ordinary refresh does not establish missing provenance.
After a bearer rejection, only a later operation may use a fresh initialized
session. Recovery may refresh the same grant against its saved exchange target;
it cannot rediscover a target from the challenge, start a browser flow, or
replay the rejected operation. A selection from the retired session cannot
send on the replacement.

The exact owner-only `ember_grant` branch of `GET /api/mcp/status` is a direct,
same-host, non-forwarded, metadata-only inspection and sends `Cache-Control:
no-store`. It returns only a review status with the opaque grant ID, or a bounded
ineligibility result. It does not require broker configuration or runtime, does
not change ordinary or broker status projections, and exposes no OAuth secrets,
account data, endpoint or scopes. Request URLs captured for diagnostics redact
the query value. This is an inspection workflow, not a UI or broker interface.

This decision qualifies only ADR-377's exclusion of OAuth-authorized servers
from the Coordinator extension surface: extension-defined `mcp_servers` remain
non-OAuth and isolated from ordinary MCP configuration. The native connection
reference is a distinct Ember-only source path. It does not change ADR-383's
broker grant contract or the stable grant identity across token refresh.

## Consequences

- Operators keep the native OAuth definition and saved grant in the existing
  native user configuration and database; the activation stores only exact
  reference metadata and the allowed tool names.
- Account selection remains the operator's responsibility. Grant IDs identify
  saved authorization lineage, not an upstream account.
- A replacement grant requires reviewing the intended account and updating the
  pin. A refresh does not. A legacy grant's owner inspection gives a bounded
  reauthorization reason instead of its grant ID.
- There is no new activation UI or broker dependency. The trusted activation
  snapshot applies at process restart.

## References

- [Coordinator extension requirements](../coordinator-extensions/requirements.md)
  and [executive summary](../coordinator-extensions/executive.md)
- [MCP requirements](../mcp/requirements.md)
- [ADR-377: Coordinator extensions are operator-activated and source-bound](377_coordinator-extensions-are-operator-activated-and-source-bound.md)
- [ADR-383: Bind local MCP capabilities to saved grants](383_bind-local-mcp-capabilities-to-saved-grants.md)
- [ADR-375: Load MCP servers from native user config](375_load-mcp-servers-from-native-user-config.md)
