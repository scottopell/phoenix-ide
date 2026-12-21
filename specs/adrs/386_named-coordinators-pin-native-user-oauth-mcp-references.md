# ADR-386: Named Coordinators pin native-user OAuth MCP references under their own spelling

- **Status:** Accepted
- **Date:** 2026-12-21
- **Affects:** REQ-CEXT-010, REQ-CEXT-009, REQ-NCO-003, REQ-MCP-013, REQ-MCP-014; `NativeOAuthInvocationKeepsItsGrantAndServingConnection`

## Context

ADR-385 gave Ember one narrowly operator-controlled reference to a native user
HTTP OAuth MCP connection, pinned by exact server name, endpoint string, saved
grant ID and tool allowlist, with an owner-only same-host metadata inspection.
ADR-381 gave named Coordinators an owner-chat, product-bound runtime whose only
tools come from explicit allowlisted extensions; their extension pool excludes
OAuth-authorized servers, and the reference path in ADR-385 was scoped to
Ember's persisted identity alone.

A named Coordinator now needs the same narrow capability: an operator wants to
let one named Coordinator call one reviewed tool on an already configured,
already signed-in native user OAuth server — without copying credentials,
standing up a second sign-in, or granting that Coordinator anything else. The
forces are the ones ADR-385 recorded: a saved slot can be replaced by a fresh
authorization under the same name and endpoint, so a server name or ready tool
list is not an approval; and the native user config must stay the only
definition and credential source.

The genuine forks: reuse Ember's exact `native_http_oauth` key for named
identities, or introduce a separate spelling; resolve the two spellings to one
type or keep two parallel activation paths; and whether a named Coordinator's
selections need their own scoping beyond the existing advertised-selection
checks.

## Options considered

1. **Extend Ember's `native_http_oauth` key to named identities.** One
   activation path, but an existing Ember-only entry would silently change
   meaning, and an operator's reviewed Ember pin cannot be told apart from a
   newly intended named grant. No rollback signal: the same bytes would mean
   two different grants depending on which identity reads them.
2. **Copy the OAuth definition or credentials into extension configuration.**
   Duplicates sources and credentials, weakens source identity, and creates a
   second authority over OAuth lifecycle. Rejected for the same reasons as in
   ADR-385.
3. **A separate `named_native_http_oauth` spelling for provisioned, enabled
   named identities, resolving after admission to the same effective native
   reference type (chosen).** The legacy spelling stays Ember-only with no
   migration or fallback, so an operator's existing reviewed pins keep their
   exact meaning, and every named grant is an explicit new operator decision.
4. **A name-based or delegated selector so operators need not resolve product
   IDs.** Adds an authorization surface that maps display names to grants;
   ADR-381 already rejected name selectors in favor of persisted product
   identity.

## Decision

A provisioned, enabled named Coordinator MAY use a native user HTTP OAuth MCP
connection only through an exact `named_native_http_oauth` reference in the
trusted user `coordinator-extensions.toml`, under that named product's persisted
conversation identity. The reference carries the same fields as Ember's:
exact native user server name, exact endpoint string, the currently saved
opaque grant ID, and a nonempty exact tool-name allowlist. The legacy
`native_http_oauth` spelling remains available only to Ember's persisted
identity; the named spelling only to a provisioned, enabled named identity.
The two spelling-key inputs stay distinct until the activation is admitted for
its product; after admission each resolves to the same effective native
reference type, and neither is renamed, migrated to or used as a fallback for
the other. A wrong-kind entry — a named entry for Ember, an Ember-spelled entry
for a named identity, a display name, a transcript ID, an unknown or disabled
identity — grants nothing.

All of ADR-385's binding contract applies unchanged: exact source, endpoint
and live saved grant checks with no name-only resolution or fallback to
ordinary MCP; grant eligibility requiring the recorded issuer, token endpoint
and client identity; same-grant refresh against the saved target without
challenge rediscovery or browser sign-in; a rejected operation failing without
replay; fresh initialized sessions and new selections after recovery; and
operator review and repinning after a new authorization, replacement or
revocation. The owner-only `ember_grant` inspection branch of
`GET /api/mcp/status` is reused exactly as it stands — same query, response
shape, `Cache-Control: no-store` handling and redaction rule — to obtain the
opaque grant ID for either pin. The named spelling introduces no UI, no broker
dependency, and no change to the inspection, ordinary MCP status or the broker
projection.

Activation is per persisted product identity: Ember and any other named
Coordinator each require an independent, separately reviewed entry, even when
they name the same saved connection. A named Coordinator's use is additionally
constrained by the named runtime's existing admission checking (REQ-CEXT-009):
persisted caller identity, enabled configuration and current head are checked
at discovery and dispatch, so a successor transcript selects its own tools and
an old head's retained selection does not admit a call. A retained selection is
scoped to the individual named runtime, the transcript binding that advertised
it, and the serving session's epoch — one runtime's selection never admits a
call in another. This scoping adds no turn-wide guarantee beyond those
existing checks, and it grants no history access: documented owner history,
explicit Ember history reads and operator SQL access to named application rows
are unchanged, and no new history store or visibility model is introduced.

## Consequences

- **Positive:** An operator can grant one named Coordinator one reviewed
  native OAuth tool with one new TOML entry and a restart, reusing the
  existing sign-in, saved grant, inspection and binding checks. Existing Ember
  pins keep their exact reviewed meaning.
- **Negative:** Operators must resolve the named product conversation ID and
  write a separately reviewed entry for each identity sharing a connection;
  there is no shorthand and no migration from the Ember spelling. A
  replacement grant still requires repinning every affected entry.
- **Neutral:** The two spellings are permanently distinct configuration
  vocabulary for the same effective reference type, chosen over a silent
  meaning change. Grant IDs remain saved-authorization lineage metadata, not
  account attestation.

## References

- [Coordinator extension requirements](../coordinator-extensions/requirements.md)
  and [executive summary](../coordinator-extensions/executive.md)
- [Named Coordinators](../named-coordinators/requirements.md)
- [ADR-385: Ember may reference a pinned native-user OAuth MCP connection](385_ember-may-reference-a-pinned-native-user-oauth-mcp.md)
- [ADR-381: Named Coordinators use owner chat and product-bound tools](381_named-coordinators-use-owner-chat-and-product-bound-tools.md)
- [ADR-377: Coordinator extensions are operator-activated and source-bound](377_coordinator-extensions-are-operator-activated-and-source-bound.md)
