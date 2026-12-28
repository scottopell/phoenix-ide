# Simple Client - Executive Summary

## Requirements Summary

The simple client is a single-file Python CLI for interacting with the Phoenix API, designed for LLM agents. It uses single-shot execution: send message, poll for completion, print response, exit. Supports creating new conversations or continuing existing ones by ID/slug. Images can be attached via command-line flags. Output is formatted with clear section delimiters for LLM comprehension. Configuration via environment variables (`PHOENIX_API_URL`, `PHOENIX_CONVERSATION`) with command-line flag overrides.

## Technical Summary

Single Python file with PEP 723 inline dependencies (httpx, click), runnable via `uv run`. CLI accepts message as argument with options for conversation, directory, images, and API URL. Polls conversation endpoint at configurable interval until state is idle or error. Image files are read and base64-encoded before sending. Output formatted with `=== USER ===`, `=== AGENT ===`, `--- TOOL USE ---`, `--- TOOL RESULT ---` delimiters.

## Status Summary

| Requirement | Status | Notes |
|-------------|--------|-------|
| **REQ-CLI-001:** Single-Shot Execution | ✅ Complete | Send, poll, print, exit |
| **REQ-CLI-002:** Conversation Management | ✅ Complete | Create new or continue by ID/slug |
| **REQ-CLI-003:** Image Support | ✅ Complete | Base64 encoding with media type |
| **REQ-CLI-004:** Output Format | ⚠️ Partial | Authenticated HTTP errors report status only; unauthenticated JSON diagnostics are bounded and sanitized. A non-idempotent custom HTTPX stream can emit an unraisable close exception. |
| **REQ-CLI-005:** Polling Behavior | ✅ Complete | Polls until idle/error with timeout |
| **REQ-CLI-006:** Configuration | ✅ Complete | Explicit PHOENIX_API_URL or --api-url, -c, -d; no implicit server selection |
| **REQ-CLI-007:** Single File Distribution | ✅ Complete | PEP 723 inline deps, uv run |
| **REQ-CLI-008:** Model Selection | ✅ Complete | --model and --access-plan for create, --list-models shows models and their access plans |
| **REQ-CLI-009:** Interaction | ✅ Complete | Authenticated conflict details are suppressed; failed SSE requests report status without reading the body |
| **REQ-CLI-010:** Introspection | ✅ Complete | --diff, --git-status, --usage, --system-prompt, --tasks |
| **REQ-CLI-011:** Discovery | ✅ Complete | --list-conversations, --search-conversations |
| **REQ-CLI-012:** Platform & Config | ✅ Complete | --version, --deployment, --env, --mcp-status, --usage-overview, --trajectory-export |
| **REQ-CLI-013:** TLS and credential transport | ✅ Complete | Verified HTTPS by default, per-invocation CA selection, explicit insecure opt-in, no passwords over HTTP, and no cookie sessions; local HTTP and TLS tests cover requests, reauthentication, and SSE |

**Progress:** 12 of 13 complete

## Connecting securely

HTTPS verifies the server certificate and the hostname in `--api-url`, including `localhost` and `.local`, using Python's system-default trust. To connect to a server signed by a private Phoenix CA, select its **public certificate** for this invocation:

```bash
uv run phoenix-client.py --api-url https://localhost:8033 \
  --ca-cert /path/to/phoenix-ca.pem --version
```

For auto-managed TLS, the server's CA is `phoenix-local-ca.pem` in `PHOENIX_TLS_DIR`, or in `tls/` beside its database when that setting is absent. Manually installed certificates use their configured CA path instead. On another machine, obtain the public CA through a trusted channel; do not copy the CA private key.

`PHOENIX_TLS_CA_FILE` is an alternative to `--ca-cert`; the flag wins if both are set, and an empty flag is an error. The selected bundle replaces the default roots without changing system-wide trust; Python's default verification flags still apply, with strict and partial-chain verification enabled where available. A self-signed server certificate can be selected the same way. The hostname still needs to match the certificate.

Python's SSL library must support the certificate's constraints. When a CA restricts permitted IP addresses, every IP address in the server certificate must be permitted, including both IPv4 and IPv6 SANs, even when connecting by DNS. If verification fails, check the CA, hostname and Python/OpenSSL support; the client does not relax checks or retry automatically. It ignores proxy settings and does not follow redirects. Python's default trust may use `SSL_CERT_FILE` and `SSL_CERT_DIR`; a selected CA bundle remains exclusive.

Set `PHOENIX_API_URL` or pass `--api-url` for every invocation. The flag overrides the environment variable. The client does not infer a destination from `.phoenix.port` or probe an unknown listener: the port record can be stale. Port 0 is rejected.

For a disposable development server only, `PHOENIX_TLS_INSECURE=1` disables certificate **and hostname** checks and prints a warning. It can expose passwords and traffic to an impostor. Unset `PHOENIX_TLS_CA_FILE` and omit `--ca-cert` when using it. `PHOENIX_TLS_INSECURE=0` keeps verification enabled; other nonempty values are errors.

Password authentication is refused over HTTP, even on loopback. An uncredentialed HTTP server remains usable, but HTTP exposes all request and response content. To authenticate, use HTTPS with a trusted certificate. The client sends the password as a bearer credential and ignores cookies on ordinary requests, reauthentication, and SSE.

## Deferred: lifecycle operations

The following operations are deliberately **not** exposed by the client because they are being reworked around the transcript/compaction refactor: archive, delete, rename, cancel (conversation), upgrade-model, regenerate-name, mark-merged, and the "continued conversation" concept's lifecycle edges beyond the continuation handoff itself (which `--continue` covers against the current live contract). Task approval flows (`approve-task`, `reject-task`, `task-feedback`, `abandon-task`) are likewise deferred until the lifecycle model settles. They can be added once that refactor lands.
