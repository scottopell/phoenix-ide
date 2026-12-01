# Federation threat model

This document explains the trust boundaries of [federation requirements](requirements.md), not an independent permissions framework.

## Assets and boundaries

Protect credentials; private conversation content and existence; filesystem information; integrity of actions; and truthful source/destination attribution. Boundaries are owner enrollment, local agent execution, authenticated HTTPS between instances, destination admission, and browser/iOS navigation.

## Trusted principals

The owner explicitly enrolls same-owner peers. Coordinator agents run unsandboxed with local OS-user authority. A receiving server trusts an authenticated enrolled sending server to attest its local conversation identity. A hostname, UUID, URL, copied skill, message text, or note is not authentication.

## Threats and required controls

| Threat | Control | Limit |
|---|---|---|
| Anonymous enumeration or a leaked UUID link | Authenticate private list/search/read/resolve/stream/action routes; do not explicitly disclose existence before authentication; no constant-time response guarantee | UUID unpredictability is only defense in depth; explicit share tokens have their own disclosure contract |
| Network interception or wrong destination | Verified HTTPS, configured trust, destination UUID check during enrollment | No handrolled VPN; overlay reachability alone does not enroll a peer |
| Credential leakage | One-time owner transfer; usable secret only at caller; verifier at receiver; no secrets in links/prompts/notes/routine output | Unsandboxed local agents can potentially access OS-user secrets |
| Redirect credential exfiltration | Do not forward credentials to unrelated origins | This does not make an arbitrary shell script safe |
| Forged sender metadata | Credential identifies source instance; supported conversation tool path derives local conversation membership | A compromised enrolled peer can lie about its own conversations |
| Notes or copied instructions becoming authority | Typed separation of note edits from connection configuration; audience-bound skills | Notes remain untrusted observations subject to revalidation |
| Duplicate work after lost response | Use endpoint-owned idempotency identity and inspect resulting state; bounded retries | No universal exactly-once guarantee; acceptance is not completion |
| Revoked caller continuing access | Reject subsequent requests using revoked enrollment | Already accepted work is not undone |
| Dev and production sharing notes accidentally | Launcher-default per-worktree data root; respect explicit configuration | Unsandboxed cwd is not isolation; operators can intentionally share roots |
| Local upward messaging disguised as peer traffic | Bind source instance and sender role at trusted boundaries; narrow remote Coordinator exception | No automatic forwarding or transitive authorization |

## Explicit non-goals

Isolation from a malicious or prompt-injected agent with unrestricted local OS authority; containment of an already compromised trusted peer; independent cryptographic signatures per conversation; distributed consistency; automated credential distribution; transparent migration; and generic backup/restore. A stolen usable bearer token impersonates its enrolled caller until revoked.

## Verification scenarios

Attempt anonymous listing and exact-ID reads; compare nonexistent and existing private-ID responses; inspect request failures and logs for secret leakage; redirect a credential-bearing call to another origin; submit forged caller fields; revoke a directional token and repeat a request; import a bundle issued for a different caller; follow a remote link in web/iOS with missing/unreachable connection; retry an ambiguous commission using the same endpoint-owned identity; and verify same-instance upward messaging remains rejected while authenticated peer Coordinator messaging is accepted.
