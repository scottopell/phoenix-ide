# ADR-352: Federation requires an owner password, bundles define the peer, and peer-facing output is narrowed

- **Status:** Accepted
- **Date:** 2026-12-03
- **Affects:** REQ-AUTH-001, REQ-AUTH-009, REQ-AUTH-010, REQ-RQD-002, REQ-RQD-004, REQ-RQD-006, REQ-RQD-011, REQ-FED-028; `specs/federation/threat-model.md`
- **Partially supersedes:** ADR-092's owner-supplied import origin; extends ADR-083's credential exclusions

## Context

An adversarial review of the federation threat model against the application found five gaps between the owner's settled decisions (owner-only enrollment, a narrow known-sensitive denylist, trusted unsandboxed agents) and the code:

1. Without `PHOENIX_PASSWORD`, every request is the owner (REQ-AUTH-001). A receiver must be network-reachable by peers, so enrollment issuance, import, and revocation were open to anyone who could reach the port; a peer bearer on an owner route was never examined.
2. Phoenix writes the suggest capability token and an unsalted SHA-256 fingerprint of the owner password into `app_settings`, which agent SQL, and therefore every enrolled peer, could read. The fingerprint permits offline password guessing.
3. Import took the peer origin from a separately typed owner value, so a typo could send the bearer to a host holding any publicly trusted certificate before destination identity was checked.
4. Peer notes, stored on the saved connection, were readable through peer SQL.
5. A peer can start agent turns on a receiver; the receiver's agent can read its own plaintext outbound peer tokens from disk, print them into a transcript, and the peer can read the transcript back. Peer-supplied error text up to the response bound reached model-visible output, and the remote message prefix placed peer-asserted identifiers next to the word "authenticated".

## Options considered

1. **Password requirement:** refuse to start with federation state and no password; refuse only federation surfaces; refuse only administration. Startup refusal breaks unrelated use; administration-only leaves peer routes answering a passwordless instance.
2. **Secret storage:** keep outbound tokens in an OS keychain or service credential store. On bare Linux and systemd the store is readable by the same OS user the agents run as, and macOS Keychain reduces to a click-through prompt, so this adds per-platform code without closing the path.
3. **Laundering:** deny message content to peer SQL; mask token-shaped text in peer-facing responses; accept and document. Denying content removes the forensic read peers are trusted with.
4. **Origin:** keep owner-typed origin to support a receiver reachable under different names; carry the origin in the bundle.

## Decision

- Federation surfaces refuse while no owner password is configured: owner federation management, every peer route before credential lookup, and every outbound peer operation, with no local fallback. The rest of a passwordless instance is unchanged. A typed proof of a configured password is required to construct an outbound peer client.
- Phoenix-written credentials are denied to agent SQL by table and column. The suggest token and its fingerprint move from `app_settings` to a dedicated table so the column-granular authorizer can deny them.
- The enrollment bundle carries the receiver origin chosen by the receiver's owner at issuance; import accepts no separate origin.
- Peer-authenticated queries additionally deny peer notes and redact the complete peer bearer shape in returned text; peer conversation reads redact the same shape. Redaction is best effort.
- Peer error text in tool output is bounded and labelled by source; remote message presentation marks conversation and transcript identifiers as asserted.
- The laundering risk itself is accepted and documented: a compromised peer can obtain its receiver's outbound tokens. Off-disk token storage is a non-goal.
- TLS trust and redirect policy remain as decided in ADR-092 and REQ-RQD-003/004; trust on first use stays excluded.

## Consequences

- Existing passwordless federated installations stop federating until a password is configured.
- Bundles issued before the origin field existed cannot be imported; the owner reissues.
- Existing suggest-token rows are moved by migration; `phx` terminals keep working.
- Peers lose read access to notes and to raw token-shaped text; the local Coordinator keeps both.
- The threat model states plainly that a peer credential is close to owner authority minus enrollment administration and remote process control.

## References

ADR-083, ADR-092, ADR-094, ADR-222; [federation threat model](../federation/threat-model.md); [auth requirements](../auth/requirements.md); [remote database query requirements](../remote-query-database/requirements.md)
