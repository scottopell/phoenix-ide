# Federation threat model

This document explains the trust boundaries of federation. It is not an independent permissions framework: the normative contracts are [federation requirements](requirements.md), [remote database query requirements](../remote-query-database/requirements.md), and [authentication requirements](../auth/requirements.md), with rationale in ADR-083, ADR-092, ADR-094, ADR-222, ADR-352, and ADR-366.

## Assets and boundaries

Protect credentials; private conversation content and existence from unauthenticated requests; filesystem information; integrity of actions; and truthful source/destination attribution. Boundaries are owner enrollment, local agent execution, authenticated HTTPS between instances, destination admission, and browser/iOS navigation.

## Trusted principals

The owner explicitly enrolls same-owner peers. Federation exists only on instances with a configured owner password (REQ-AUTH-010): without one, owner-management, peer, and outbound federation surfaces refuse, because a passwordless instance treats every network request as the owner.

Agents with Bash run unsandboxed with local OS-user authority; this includes the Coordinator and every ordinary conversation outside Explore mode. A receiving server trusts an authenticated enrolled sending server to attest its local conversation identity. A hostname, UUID, URL, copied skill, message text, note, or peer-supplied identifier is not authentication.

An enrolled peer is trusted with the operational surface, which is broad: forensic read of the receiver's database other than denied credential columns and peer notes (REQ-RQD-006, REQ-RQD-011); messages to ordinary top-level conversations; native creation of ordinary conversations in any destination directory; Goal prepare/apply; automatic-continuation preference; Continue; and watches. Messages and creations start agent turns that run with the receiver's OS authority. A compromised peer can therefore act through the receiver's agents; only enrollment administration and remote Bash/process control are withheld.

## Threats and required controls

| Threat | Control | Limit |
|---|---|---|
| Anonymous enumeration or a leaked UUID link | Owner authentication on private list/search/read/resolve/stream/action routes; unauthenticated requests do not explicitly disclose existence; a route inventory test classifies every route as owner, peer, or named-public | Enrolled peers can learn existence (peer routes return not-found by design); no constant-time response guarantee; UUID unpredictability is only defense in depth; share tokens have their own disclosure contract |
| Passwordless instance exposing administration | Federation surfaces refuse while no owner password is configured (REQ-AUTH-010) | The rest of a passwordless instance remains open to anyone who can reach it (REQ-AUTH-001) |
| Network interception or wrong destination | HTTPS only, no redirects followed (REQ-RQD-003); platform roots or one pinned per-peer private CA, no trust on first use (REQ-RQD-004, ADR-092); the bundle carries the receiver origin so import has no hand-typed address; every request carries and every response verifies destination identity (REQ-RQD-005) | Platform-root trust accepts any publicly trusted certificate for the bundle's host; no handrolled VPN; overlay reachability alone does not enroll a peer |
| Credential leakage | The issuance response is the only disclosure of the raw token. The receiver stores a SHA-256 verifier. Agent SQL denies reads of known Phoenix-written credentials, including session tokens and password fingerprints, share tokens, OAuth credentials, and federation credentials. Peer tokens have no `Debug` or log path. | The caller stores its outbound token in plaintext in its database, where same-OS-user agents can read it. |
| Credential transfer | The enrollment bundle (receiver identity, caller identity, receiver origin, TLS trust, token) is moved out of band by the owner and imported on an owner-authenticated route | The bundle is unsigned; its caller binding only rejects an honest mistake; whoever holds it holds the credential; re-import replaces the saved connection |
| Peer-triggered credential laundering | Best-effort masking of peer-token-shaped text in peer-facing query and read responses (REQ-RQD-011, REQ-FED-028) | Masking only prevents accidental exposure. A peer can ask the receiver's agent to read the receiver's outbound tokens from disk and print them, and the peer writes its own SQL, so it can transform text before masking sees it (for example with `hex`) or echo it through SQLite error text. A compromised peer can obtain its receiver's outbound tokens and impersonate the receiver to third peers |
| Forged sender metadata | Credential identifies source instance; destination stamps that identity onto remote origins; supported conversation tool path derives local conversation membership | A compromised enrolled peer can lie about its own conversations; peer-asserted conversation identifiers are labelled as asserted |
| Peer text steering an agent | Peer messages enter as literal text with a remote-origin prefix; peer error text in tool output is bounded and labelled as peer-supplied (REQ-FED-028) | Remote content is untrusted input, not authority; this is a prompt-injection surface, not a sandbox |
| Peer wait notifications steering the Coordinator | Remote wait events carry only identifiers, kind, sequence and time, never question, option, plan or other agent-authored text; the watching instance frames them as waits, not completion, and labels conversation and transcript identifiers as asserted (REQ-FED-029) | A compromised peer can fabricate or flood wait events within the subscription's backlog bounds and gap rules; current wait content must be read with `read_conversation`, which returns peer text as untrusted input |
| Notes or copied instructions becoming authority | Notes are not configuration and are denied to peer queries; audience-bound skills | Notes remain untrusted observations subject to revalidation; the local Coordinator can read them, and once a local agent prints them they are ordinary transcript text that peers can read |
| Duplicate work after lost response | Endpoint-owned idempotency identity and inspection of resulting state; bounded retries | No universal exactly-once guarantee; acceptance is not completion |
| Revoked caller continuing access | Subsequent requests using a revoked or replaced credential are rejected | Already accepted work is not undone. Message replay receipts and native-create status are owned by the source instance and remain readable after re-enrollment of the same instance; Goal preparations are owned by the enrollment and are not inherited |
| Dev and production sharing notes accidentally | Launcher-default per-worktree data root; respect explicit configuration | Unsandboxed cwd is not isolation; operators can intentionally share roots |
| Peer reaching the receiver's Coordinator | Peer messages resolve through the same target rules as local cross-conversation messages: the Coordinator chain and sub-agents are rejected | A peer-Coordinator sender attestation is a label, not extra authority; watch notifications are a separate subscription path; there is no Coordinator-to-Coordinator messaging and no automatic forwarding |

## Explicit non-goals

Isolation from a malicious or prompt-injected agent with unrestricted local OS authority; containment of an already compromised trusted peer; off-disk storage of outbound peer tokens; independent cryptographic signatures per conversation or per bundle; distributed consistency; automated credential distribution; transparent migration; and generic backup/restore. A stolen usable bearer token impersonates its enrolled caller until revoked.

## Verification scenarios

Attempt anonymous listing and exact-ID reads. Compare nonexistent and existing private-ID responses without authentication. Run the route inventory test. Use enrollment, import, subscription, peer, and outbound federation on an instance without an owner password and observe refusal without local execution.

Inspect request failures and logs for secret leakage. Redirect a credential-bearing call to another origin. Attempt to read session tokens and password fingerprints, share tokens, OAuth credentials, and federation credentials through agent SQL. Attempt to read peer notes through peer SQL. Return peer-token-shaped text through peer query and read responses.

Import a bundle and confirm the saved origin is the bundle's. Submit forged caller fields. Revoke a directional token and repeat a request. Import a bundle issued for a different caller. Follow a remote link in web/iOS with a missing or unreachable connection. Retry an ambiguous commission using the same endpoint-owned identity. Send from a peer to the receiver's Coordinator chain and to a sub-agent and observe rejection.
