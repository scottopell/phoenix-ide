# Auth & Share -- Requirements

## User Stories

### Story 1: Protect My Instance

As a developer running Phoenix IDE in a shared workspace (DD workspaces,
exe.dev), I need to prevent coworkers from accidentally or intentionally
sending messages, approving tasks, or abandoning conversations on my
instance, so that my agent sessions are not disrupted by unauthorized
actions through auto-forwarded ports.

### Story 2: Share My Session

As a developer working with an agent on a complex task, I want to share
a live view of my conversation with coworkers so they can follow along
in real-time for pair programming, demos, or review -- without giving
them the ability to interfere with the agent's work.

### Story 3: Demo to a Group

As a developer demoing Phoenix IDE to my team, I need multiple coworkers
to view the same conversation simultaneously so the whole team can watch
the agent work in real-time.

---

### REQ-AUTH-001: Password-Gated Access

WHERE the `PHOENIX_PASSWORD` environment variable is set
THE SYSTEM SHALL require a matching password for all API endpoints
AND reject requests without a valid password with HTTP 401

WHERE `PHOENIX_PASSWORD` is not set
THE SYSTEM SHALL allow requests without authentication except federation surfaces governed by REQ-AUTH-010 and the owner-only named Coordinator surfaces governed by REQ-API-036/037.

**Rationale:** Developers in shared workspaces need a simple way to lock
their instance. When not in a shared environment, auth adds no value and
should not impose friction.

---

### REQ-AUTH-002: Credential Verification

WHEN a request presents a session-token cookie
THE SYSTEM SHALL grant access if the token is a currently-valid
server-issued session token and the request satisfies REQ-AUTH-012

WHEN a request presents a password via the `Authorization: Bearer` header
THE SYSTEM SHALL compare it against `PHOENIX_PASSWORD` using constant-time
string comparison
AND grant access if the values match and the request satisfies REQ-AUTH-012

WHERE `PHOENIX_PASSWORD` begins with `phx_peer_` but does not have the complete receiver-issued peer bearer shape
THE SYSTEM SHALL admit it as an owner password and SHALL apply the same exact-match login and Bearer behavior

WHEN `PHOENIX_PASSWORD` has the complete receiver-issued peer bearer shape
THE SYSTEM SHALL reject the configuration before serving requests

THE SYSTEM SHALL rate-limit password comparisons per client peer address,
locking out a peer after repeated failures within a window; session-token
validation SHALL NOT be rate-limited

**Rationale:** Browsers hold an opaque server-issued session token, so the
password never rides in a cookie; non-browser API clients present the
password directly via Bearer. Throttling password comparisons (but not
token checks) per real peer address blocks brute-force guessing through any
password-checking endpoint without locking out legitimate token-bearing
clients.

---

### REQ-AUTH-003: Login Flow

WHEN an unauthenticated user opens the owner web app in a secure browser context
THE SYSTEM SHALL display a single-field password prompt instead of the app

WHEN the owner web app requires password authentication and the browser reports an insecure context
THE SYSTEM SHALL explain that HTTPS or loopback development access is required instead of displaying a password prompt or opening the owner app.

WHEN the user submits the correct password
THE SYSTEM SHALL mint a session token, store it server-side, set it in a
persistent cookie, AND redirect to the originally requested page

WHEN the user submits an incorrect password
THE SYSTEM SHALL display an error message and remain on the login page

**Rationale:** The cookie carries a session token rather than the password,
and persists across page refreshes so the user enters the password once per
browser session, not on every page load. Tokens are persisted server-side
and survive a restart, so a redeploy does not invalidate logged-in browsers;
each token is valid until its expiry (matching the cookie lifetime).

---

### REQ-AUTH-004: Share Token Creation

WHEN an authenticated owner navigates to `/share/c/{slug}` with GET
THE SYSTEM SHALL look up the conversation by slug
AND for a conversation eligible for sharing, return the existing share token or generate and persist a random unguessable token if absent
AND redirect to `/s/{token}`.

THE SYSTEM SHALL NOT issue or return a share token in response to HEAD or for any named Coordinator transcript.

**Rationale:** The owner's workflow is: copy the conversation URL, change
`/c/` to `/share/c/`, and send the resulting URL to coworkers. The redirect
produces a canonical share URL with a random token that is safe to share
publicly.

---

### REQ-AUTH-005: Read-Only Share View

WHEN a viewer navigates to `/s/{token}` with a valid share token for a conversation eligible for sharing
THE SYSTEM SHALL display the full conversation history, including published visualization previews
AND SHALL allow read-only expansion, escaped source inspection, and download of those visualizations
AND stream live updates via SSE (new messages, state changes)
AND NOT display any input controls, mutation buttons, or settings

WHEN a viewer navigates to `/s/{token}` with an invalid or revoked token, or with a token for a named Coordinator transcript
THE SYSTEM SHALL return HTTP 404 without exposing history or live updates.

**Rationale:** Viewers get full context (all messages from the start) plus
live updates, making the share link useful for pair programming and demos.
No input controls means no ambiguity about what viewers can do.

---

### REQ-AUTH-006: Share Token Exemption from Auth

WHERE `PHOENIX_PASSWORD` is set
THE SYSTEM SHALL exempt `/s/{token}` and `/api/share/{token}` routes from password authentication
AND validate only the share token itself

WHEN a share viewer requests a published visualization's preview, source, or download
THE SYSTEM SHALL resolve the conversation from the valid share token on every request
AND SHALL NOT grant access to an artifact owned by any other conversation
AND SHALL reject requests using invalid or revoked tokens with HTTP 404

**Rationale:** The whole point of sharing is that coworkers access without
the password. The share token is the authorization -- it grants read-only
access to one specific conversation.

---

### REQ-AUTH-007: Multiple Simultaneous Viewers

WHEN multiple viewers connect to the same share URL simultaneously
THE SYSTEM SHALL serve each viewer independently
AND stream SSE events to all connected viewers

**Rationale:** Demos and team reviews involve multiple viewers watching
the same conversation. The SSE broadcast channel already supports multiple
subscribers.

---

### REQ-AUTH-008: Share Token Persistence

THE SYSTEM SHALL persist share tokens to the database
AND restore them on server restart

**Rationale:** Share tokens represent a user decision ("I want to share
this conversation"). They should survive server restarts so shared links
don't break unexpectedly.

### REQ-AUTH-009: Federation Enrollment Authority

WHEN an owner-authenticated caller issues or replaces a directional federation enrollment
THE SYSTEM SHALL mint a random receiver-issued bearer credential for exactly one caller instance identity and SHALL return the raw credential only in that issuance response

WHEN a replacement enrollment commits for a caller instance identity
THE SYSTEM SHALL revoke the previous active credential atomically and SHALL retain exactly one active credential verifier for that caller

WHEN an owner-authenticated caller revokes a federation enrollment
THE SYSTEM SHALL prevent that credential from authorizing subsequent peer operations

WHILE a peer credential is presented to an owner-management route
THE SYSTEM SHALL reject it without treating peer authentication as owner authentication

THE SYSTEM SHALL keep valid owner passwords structurally disjoint from receiver-issued peer bearer credentials
SO THAT one raw bearer cannot inhabit both owner and peer authority domains

THE SYSTEM SHALL persist only a nonrecoverable verifier of the peer credential and SHALL deny that verifier through bounded agent SQL reads

THE SYSTEM SHALL deny bounded agent SQL reads of every credential Phoenix itself writes, including owner session tokens and their password fingerprints, share tokens, MCP OAuth secrets and tokens, federation credential verifiers, and outbound peer bearer credentials

---

### REQ-AUTH-010: Federation Requires an Owner Password

WHERE `PHOENIX_PASSWORD` is not set
THE SYSTEM SHALL refuse federation enrollment issuance, replacement, and revocation, peer-connection import, and owner federation subscription operations with an explicit federation-requires-password error
AND SHALL refuse every peer-authenticated federation route before credential lookup or handler work
AND SHALL fail every outbound peer operation explicitly, without executing it locally or against another peer

WHERE `PHOENIX_PASSWORD` is set
THE SYSTEM SHALL apply the owner and peer authentication rules of REQ-AUTH-001 and REQ-AUTH-009 to those surfaces

**Rationale:** Without a password every request reaching the server is treated as the owner, so enrollment administration would be open to the network that peers must be able to reach. See ADR-352.

---

### REQ-AUTH-011: Retire Command Suggestion Credentials

WHEN upgrading a Phoenix database that contains a legacy command suggestion token or its associated password fingerprint
THE SYSTEM SHALL discard those credential records
AND SHALL preserve credentials for other capabilities.

---

### REQ-AUTH-012: Owner Browser Origin Isolation

WHERE an owner password is configured
THE SYSTEM SHALL reject an authenticated owner request or login request with HTTP 403 when Fetch Metadata identifies a cross-origin request or a present `Origin` is malformed, ambiguous or opaque
AND SHALL apply the same check to HTTP requests, SSE admissions, and WebSocket upgrades.

WHEN granting owner access through a session cookie
THE SYSTEM SHALL require browser metadata identifying a same-origin request or a user-initiated direct GET navigation without an `Origin` that is not an upgrade
AND SHALL NOT interpret missing browser metadata as same-origin.

WHEN Fetch Metadata identifies a same-origin request
THE SYSTEM SHALL use that browser-facing relationship even if the backend address differs.

WHEN Fetch Metadata is absent and a valid `Origin` is present
THE SYSTEM SHALL require that origin to match the request authority and native listener scheme.

WHEN a non-browser client submits the login password or presents an explicit owner bearer without browser metadata
THE SYSTEM SHALL apply ordinary owner credential checks without requiring a browser origin.

THE SYSTEM SHALL NOT derive browser origin trust from client-supplied forwarding headers.
