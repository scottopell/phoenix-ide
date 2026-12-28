# ADR-403: The simple client verifies local TLS

- **Status:** Accepted
- **Date:** 2026-12-28
- **Affects:** REQ-CLI-004, REQ-CLI-006, REQ-CLI-009, REQ-CLI-013

## Context

The simple client sends the owner password as a bearer credential. It skips certificate checks for loopback and `.local` hosts, although `.local` may resolve to another machine. Automatic Phoenix TLS uses a private CA that the client may not trust by default. Some development servers use uncredentialed HTTP or self-signed certificates. A worktree port or PID record can outlive its server and identify an unrelated listener; a TLS handshake cannot prove that listener belongs to the worktree.

## Options considered

1. **Trust local-looking hosts without verification.** Existing local setups work, but locality is not server authentication.
2. **Verify HTTPS, add a selected CA and retain explicit insecure development access.** Private trust is scoped to the selected client, but existing private-CA setups must select the CA and an insecure opt-in remains dangerous.
3. **Require verified HTTPS for every connection and remove insecure development access.** This eliminates the bypass, but prevents uncredentialed plaintext development servers and deliberate disposable test setups.

## Decision

Choose option 2. Verify the certificate and hostname for every HTTPS destination by default, using `ssl.create_default_context()` for Python's system trust. Let the caller select a CA bundle for this client, replacing its default roots; do not follow redirects or use ambient proxies. Python's system trust may honor `SSL_CERT_FILE` and `SSL_CERT_DIR`; an explicitly selected CA remains exclusive. An explicit `PHOENIX_TLS_INSECURE=1` disables both checks with a warning, but never permits bearer passwords over HTTP. Reject a supplied password on HTTP before making a request and reject password prompting when an HTTP server requests authentication. Keep uncredentialed HTTP available.

Apply the same policy to ordinary requests, reauthentication and SSE. Do not retry verification failures with weaker checks. Preserve Python's default verification flags and enable strict and partial-chain checks when available; rely on Python/OpenSSL for certificate constraints rather than disabling them for particular hostnames.

For HTTP errors on requests carrying `Authorization`, report the status without reading response bodies or headers or showing exception details. Server messages can encode a bearer password in arbitrarily many forms, so redaction cannot make them safe. Unauthenticated bounded JSON errors may retain sanitized diagnostics; failed SSE requests are status-only.

Require a server URL through `--api-url` or `PHOENIX_API_URL`; do not auto-select from worktree port, PID or proxy records or probe an unidentified listener. This deliberately removes implicit worktree and port-8000 selection: callers must select the intended server even when a port record exists. A scheme check or an authentic certificate alone would not establish the listener's worktree identity.

Validate locally determinable usage errors before connecting. Reject port 0 before constructing an HTTP client, negative search limits, empty or non-string answers, non-positive response timeouts, negative or non-finite polling intervals, unreadable or unsupported images, and an explicitly empty API URL instead of proceeding to a server.

## Consequences

- **Positive:** Local-looking hosts no longer silently receive credentials without server authentication. A chosen private CA does not change system-wide trust or follow redirects to another origin.
- **Negative:** Existing HTTPS setups using a private CA must select it or install trust in Python's default roots. Password-authenticated HTTP setups must move to HTTPS. Existing implicit server-selection users must specify their URL. The explicit insecure mode still exposes credentials to an impersonator.
- **Negative:** Authenticated conflict details are deliberately suppressed, including useful server explanations that the client previously displayed. Callers receive the HTTP status instead.
- **Negative:** Strict verification can reject malformed private certificate chains that older Python defaults accepted. When the CA restricts IP addresses, all IP SANs must satisfy the constraints, including IPv4 and IPv6 SANs on a connection by DNS.
- **Neutral:** Uncredentialed HTTP remains available, and its content remains visible on the network. A self-signed certificate may be selected explicitly if the Python/OpenSSL verifier accepts it.

## References

- `specs/simple_client/requirements.md`, REQ-CLI-013
- `specs/simple_client/executive.md`, Connecting securely
- `PhoenixClient`, `_tls_verify`
