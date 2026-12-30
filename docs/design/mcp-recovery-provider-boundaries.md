# MCP recovery: provider and broker limits

**Scope:** Normal **Sign in again** uses first-login discovery to obtain an
explicit request, then checks it against the exact saved legacy ceiling. It
never assumes provider defaults or asks an owner to type scopes. The separate
owner API can inspect a literal ceiling or submit a reviewed explicit request.
Neither route carries approvals to the new grant. This does not establish the
cause or resolution of any past provider incident.

| Published provider behavior | What it means for this flow |
| --- | --- |
| [Google Calendar API scopes](https://developers.google.com/workspace/calendar/api/auth) lists `calendar.events.readonly` as viewing events on **all** calendars. [Google web-server OAuth](https://developers.google.com/identity/protocols/oauth2/web-server) uses space-delimited scopes and documents `access_type=offline` for obtaining a refresh token, subject to the OAuth application's rules and token issuance. | Calendar API documentation is not the contract for a particular MCP gateway. Only use a permission when that exact gateway documents it as requestable and it fits the literal saved ceiling and configured minimum. The owner form does not add offline access parameters or guarantee a renewable grant. A read scope is not an input restriction to one calendar. |
| [Slack OAuth for installed apps](https://docs.slack.dev/authentication/installing-with-oauth/) documents comma-separated app scopes and distinguishes bot `scope` from `user_scope`. [Slack MCP](https://docs.slack.dev/ai/mcp-server/) documents its OAuth client and authorization-server metadata support. [Slack app token rotation](https://docs.slack.dev/authentication/using-token-rotation/) documents expiring tokens and refresh credentials under its rotation rules. | Do not assume those app-install parameters or rotation rules establish the intended account, token lifetime, or scope semantics for an MCP authorization. A synthetic change from `read.a,read.b` to `read.b,read.a` changes the literal token even if a grant ID is unchanged. Phoenix does not split or sort it. |

A provider `invalid_scope` response does not by itself identify the offending permission. A local grant-validation failure can also have several causes. Do not retry a provider merely to test a guess. If documented requestable permissions cannot fit the saved ceiling, the safe next step is for the provider or administrator to identify a supported request. Don't fall back to defaults, reload to force refresh, or delete a working connection.

**A simpler guided request** could offer one reviewed operation and its exact documented scope set for one provider/resource. Only offer it after the request semantics, configured minimum and bounded grant are verified; never populate it from the saved grant. Enforce narrower tool arguments in an operator-controlled typed operation, not by treating a scope label as an argument filter. Until a concrete provider contract is approved, keep manual owner review. Automatic same-account continuity also needs provider-verified stable subject and tenant where applicable, plus the exact recorded target and proven lifetime/refresh behavior. No new identity probes or permissions are implied.

**Broker usability is separate:** a broker owner inspection is review metadata, not an approval; the authenticated client's `check` only clears that exact local source and tool. `discover` and `call` assess actual acquisition. A passive refusal after expiry means withhold cached results; it neither proves a token is absent nor makes **Connected** false for ordinary MCP. See [broker client guidance](../mcp-broker-client.md#expiry-and-owner-sign-in).

## A verified proxy that spells Google identity scopes differently

An administrator who has verified the proxy's authorization **and** token-response
behavior can opt in for one native slot in the private Phoenix `config.toml`. Add
this table under the existing slot; keep its `type`, `url`, and any other OAuth
options. If the slot has `oauth = true`, remove that scalar so `oauth` can be a table.

```toml
[mcp_servers.example.oauth.legacyGoogleIdentityScopes]
issuer = "https://auth.example.com"
authorizationEndpoint = "https://auth.example.com/authorize"
tokenEndpoint = "https://auth.example.com/token"
clientId = "existing-registered-client-id"
```

Use the exact client-facing metadata URLs and the **existing** OAuth client ID
for this slot. The client ID in this table is a pin, not a request to register or
change clients. Leave `oauth.clientId` unset for a dynamically registered client.
Settings does not show the saved client ID. For a URL-only slot using the shared
callback, an administrator can read only the nonsecret ID using Phoenix's local
read-only `query_database` on the instance that holds the registration:

```sql
SELECT client_id FROM mcp_oauth_registrations
WHERE auth_server = 'https://auth.example.com';
```

The database key omits trailing slashes from the issuer; use the exact advertised
issuer in the TOML. Keep the existing callback and registration. If there is no
matching row, do not guess the ID or register a different client to use this option.
After reloading MCP connections, use **Sign in again**. If a pin does not match,
Phoenix will not offer a replacement link. The proxy must explicitly report its
issued scopes. Google's `email` and `profile` pairs are the only equivalent
spellings; either or both spellings of a pair may be returned. The configured
minimum, raw provider scope evidence, and grant-pinned approvals still use their
original spellings. This does not prove account continuity or refreshability.
