# HTTP(S) listener threat model

## Security target

Phoenix aims to support a **single-owner instance directly reachable from the public Internet over HTTPS**, without relying on a private network, VPN, or authenticating proxy. This is an engineering target, not a statement that a particular build or deployment meets it. See the [claim ladder](executive.md#http-listener-claim-ladder) for verification status.

The same application boundary applies on a company intranet: network membership conveys no authority. A trusted reverse proxy, including an identity-aware edge such as Cloudflare Access, can add controls; it is not a prerequisite for the direct HTTPS profile. Passwordless loopback is a development exception, not a secure daily-use or port-forwarded profile.

## Assets and trust boundaries

- **Owner authority:** Phoenix agents and terminals can act with the permissions of the server OS account. Owner authentication protects that authority as well as private transcripts, files, credentials, and conversation existence.
- **Untrusted callers:** Assume arbitrary network clients can reach supported ingress, and the owner may visit untrusted websites while signed in. Network location, browser reachability, and knowledge of a resource identifier are not authorization. Assume an observer can see or tamper with unprotected traffic.
- **Deliberate exceptions:** The public UI shell, static assets, version and login bootstrap disclose no private data. A share link is a bearer capability for one conversation's read-only data and live updates; the MCP OAuth callback is scoped to pending authorization state. Federation has its own enrollment, authority, and transport model; an enrolled peer is not an owner credential. See [Auth & Share requirements](requirements.md) and the [federation threat model](../federation/threat-model.md).
- **Operator-controlled infrastructure:** The operator controls the host, service credentials, DNS, certificate lifecycle, and any trusted proxy. A proxy-terminated deployment must prevent bypass of the intended ingress, protect the backend hop according to its network exposure, and supply authoritative forwarding metadata wherever Phoenix relies on it.

## Goals

1. **Enforce authorization on every surface.** Private reads, mutations, SSE admissions and WebSocket upgrades enforce the correct authority. A capability cannot be reused outside its scope. Unauthenticated requests do not explicitly disclose private resource existence. Revoked credentials do not authorize new requests or connections; handling of already-admitted streams must be stated separately from that guarantee.
2. **Protect the browser boundary.** Untrusted web origins cannot read private state or cause an owner action just because the browser can reach Phoenix or holds a session. Evaluate HTTP mutations and WebSocket upgrades separately from CORS.
3. **Protect transport and reject unsafe public configuration.** Credentials and private data travel over verified HTTPS at public ingress. The public profile requires Phoenix owner authentication and must not silently fall back to plaintext or passwordless owner access. If a proxy terminates TLS, the browser-facing session still needs secure cookie handling and the proxy must not widen authority.
4. **Bound routine unauthenticated abuse.** Define and verify limits for credential guessing and resource use by unauthenticated requests, including connection establishment. Do not treat spoofable request metadata as caller identity.

## Non-goals

- Multi-user tenancy, roles, or isolation between people sharing owner authority.
- Containment after compromise of the host, owner account, trusted proxy or an agent already running with unrestricted OS-user authority.
- Preventing share recipients from copying disclosed content or undoing actions already accepted before revocation.
- Absorbing volumetric DDoS or defending the passwordless development profile from untrusted websites or local processes.

The detailed application contracts remain in the owning requirements and Allium specs. This model states the security target and does not assert that gaps against it are already fixed.

Operator guidance for certificate trust: [TLS guide](../../TLS.md).
