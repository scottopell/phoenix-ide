# Simple Client

## User Story

As an LLM agent or developer, I need a simple command-line client to interact with the Phoenix API so that I can test and use the system without requiring the full React web UI.

## Requirements

### REQ-CLI-001: Single-Shot Execution

WHEN user runs the client with a message
THE SYSTEM SHALL send the message to the conversation
AND poll for completion
AND print the agent's response
AND exit

WHEN agent response includes tool use and results
THE SYSTEM SHALL display tool names, inputs, and outputs in readable format

**Rationale:** LLM agents work best with discrete command invocations rather than interactive sessions. Single-shot execution fits naturally into agent tool use patterns.

---

### REQ-CLI-002: Conversation Management

WHEN user specifies conversation ID or slug
THE SYSTEM SHALL continue that existing conversation

WHEN user specifies working directory without conversation
THE SYSTEM SHALL create a new conversation in that directory

WHEN neither is specified
THE SYSTEM SHALL use current working directory for new conversation

**Rationale:** Agents need to both start new conversations and continue existing ones.

---

### REQ-CLI-003: Image Support

WHEN user provides image file paths
THE SYSTEM SHALL read and base64-encode the images
AND include them in the message payload

WHEN an image file cannot be read or has an unsupported type
THE SYSTEM SHALL report an error before discovery or any other network connection

**Rationale:** Agents need to share screenshots and diagrams with Phoenix.

---

### REQ-CLI-004: Output Format

WHEN displaying agent response
THE SYSTEM SHALL format output for LLM comprehension:
- Clear section delimiters for message boundaries
- Tool use blocks with name and input
- Tool result blocks with output
- Final text response clearly marked

WHEN displaying errors
THE SYSTEM SHALL print to stderr with clear error indication

WHEN an HTTP request receives an unsuccessful response
THE SYSTEM SHALL report its status and exit non-zero, even if reading, decoding, or closing the response fails.
If the request has an `Authorization` header, the client SHALL NOT inspect the response body or response headers, or print server-controlled details or exception text. It MAY add fixed guidance based only on the local operation and status. In particular, authenticated conflict details are suppressed because a server message can encode credentials in arbitrary ways.
For an unauthenticated non-SSE response, the client SHALL inspect a body only when its media type is `application/json`, its content and transfer encodings are identity, and a valid `Content-Length` is at most 16 KiB. It SHALL reject other bodies without reading or decompressing them.
The client SHALL read eligible bodies as raw bytes, stopping at the declared length and rejecting a chunk that exceeds the remaining allowance. It SHALL close the response and raw iterator without displaying close errors. It SHALL use a short per-read timeout and an overall deadline checked between chunks; a synchronous transport that does not yield or honor its read timeout cannot be interrupted by this deadline.
WHEN an eligible body is a valid JSON object with a non-empty `error` string, THE SYSTEM SHALL include the string, whether or not `error_type` is present. It SHALL reject JSON containing `NaN`, `Infinity`, or `-Infinity`, replace non-printable characters with spaces, and limit the displayed message to 1024 characters plus a truncation marker.
The client SHALL NOT print response headers, raw non-JSON bodies, or transport exception details, and SHALL NOT follow redirects.

**Rationale:** Output must be easily parsed by LLM agents reading the response.

---

### REQ-CLI-005: Polling Behavior

WHEN waiting for agent completion
THE SYSTEM SHALL poll the conversation endpoint at reasonable interval
AND continue until conversation state is idle or error

WHEN conversation enters error state
THE SYSTEM SHALL display error message and exit with non-zero code

WHEN polling times out (configurable, default 10 minutes)
THE SYSTEM SHALL exit with timeout error

WHEN `--timeout` is not positive or `--poll-interval` is negative or non-finite
THE SYSTEM SHALL report a usage error before any network connection

**Rationale:** Simple polling avoids SSE complexity while still providing completion detection.

---

### REQ-CLI-006: Configuration

WHEN an API endpoint is needed
THE SYSTEM SHALL use `--api-url` if supplied, or otherwise `PHOENIX_API_URL`.

WHEN neither provides a URL
THE SYSTEM SHALL report an error naming both options without connecting to any server.
The client SHALL NOT select a server from worktree port, PID, or proxy records, or probe an unidentified listener.
An explicitly empty `--api-url` SHALL be rejected instead of falling back to the environment.

WHEN the URL specifies port 0
THE SYSTEM SHALL reject it before constructing an HTTP client or making a request.

WHEN command-line usage is invalid and the error can be determined without server data
THE SYSTEM SHALL report the usage error before any network connection.

WHEN conversation is specified
THE SYSTEM SHALL accept either:
- `--conversation` or `-c` flag with ID or slug
- `PHOENIX_CONVERSATION` environment variable

**Rationale:** Environment variables enable persistent configuration; flags enable per-invocation override.

---

### REQ-CLI-008: Model Selection

WHEN user specifies `--model` flag
THE SYSTEM SHALL pass the model ID to the create conversation request
AND the conversation SHALL use that model instead of the server default

WHEN user specifies `--access-plan NAME` while creating a conversation
THE SYSTEM SHALL pass it as `access_plan` in the create conversation request
AND the server SHALL route the conversation through that access plan

WHEN user runs `--list-models`
THE SYSTEM SHALL query the API for available models
AND print each model's ID, provider, and description
AND print the access plans that serve each model, default plan first and marked `*`, when the server reports them
AND exit without sending a message

WHEN `--model` or `--access-plan` is used with `--conversation` (continuing existing conversation)
THE SYSTEM SHALL ignore the flag (the client only sets model and access plan at creation)

**Rationale:** Agents and developers need to select specific models without using the web UI. Listing models enables discovery of what's available through the current LLM configuration.

---

### REQ-CLI-007: Single File Distribution

WHEN client is distributed
THE SYSTEM SHALL be a single Python file
AND use PEP 723 inline script metadata for dependencies
AND be runnable via `uv run client.py`

**Rationale:** Single file with inline deps maximizes portability and simplifies distribution.

---

### REQ-CLI-009: Interaction

WHEN a conversation is paused awaiting a user response
THE SYSTEM SHALL let the agent answer via `--respond KEY=VALUE` (repeatable)
AND accept `--respond-json` only as an object whose answer values are non-empty strings
AND reject empty answers to `--respond` before discovery or any other network connection
AND let the agent dismiss the question via `--dismiss-question`

WHEN a conversation is in a user-resumable error state
THE SYSTEM SHALL let the agent dismiss the error via `--dismiss-error`

WHEN a steering message is queued
THE SYSTEM SHALL let the agent cancel it via `--cancel-steer MSG_ID`

WHEN a conversation is in a context-exhausted state
THE SYSTEM SHALL let the agent continue it via `--continue` with a handoff message
AND print the successor conversation's id and status

WHEN any interaction flag is used without `--conversation`
THE SYSTEM SHALL exit with a usage error before contacting the server

WHEN the conversation is not in the required state
THE SYSTEM SHALL exit non-zero and report the HTTP conflict status. It SHALL suppress authenticated server conflict details and MAY display an eligible unauthenticated JSON message as specified in REQ-CLI-004.

WHEN an SSE request receives an unsuccessful HTTP response
THE SYSTEM SHALL report its status and exit non-zero without reading the response body.

**Rationale:** An agent driving Phoenix needs to resolve the states that pause a conversation — questions, resumable errors, queued steering messages, and context exhaustion — not just send messages. Task approval flows are out of scope for this requirement (see `executive.md` for the deferral note).

---

### REQ-CLI-010: Introspection

WHEN the agent passes `--conversation <conv>` with a read-only introspection flag
THE SYSTEM SHALL fetch and print the corresponding server projection:
- `--diff`: worktree diff against the base branch
- `--git-status`: git status snapshot
- `--usage`: token usage totals
- `--system-prompt`: system-prompt inspection; for ordinary filesystem conversations, a fresh preview based on current files and the full native registry for the conversation's authority. It may omit live-only instructions, including shared-worktree precautions and approved Explore directions, and may differ from a live turn or terminal grace request
- `--tasks`: task files in the conversation's working directory

WHEN an introspection flag is used without `--conversation`
THE SYSTEM SHALL exit with a usage error before contacting the server

**Rationale:** An agent that just sent a message often needs to inspect what changed (diff, git status) or the conversation's configuration (system prompt, model usage) before deciding what to do next. Surfacing these as structured output avoids shelling out to `git` in the worktree, which the client never exposes.

---

### REQ-CLI-011: Discovery

WHEN the agent runs `--list-conversations`
THE SYSTEM SHALL list all non-archived conversations and exit

WHEN the agent runs `--search-conversations QUERY`
THE SYSTEM SHALL search conversation contents and print matching hits
AND accept `--search-limit N` to cap the number of hits

WHEN `--search-limit` is negative
THE SYSTEM SHALL reject it before making any request.

**Rationale:** An agent that wants to continue a prior conversation by topic rather than by memorized slug needs a way to find it by content. Listing and search let the agent discover conversations by content.

---

### REQ-CLI-012: Platform & Config

WHEN the agent runs a platform/config flag
THE SYSTEM SHALL fetch and print the corresponding read-only server state and exit:
- `--version`: server build version and git SHA
- `--deployment`: deployment info (build, network, TLS, resources, disk)
- `--env`: server environment info
- `--mcp-status`: status of all connected MCP servers
- `--usage-overview`: aggregate token usage across all conversations
- `--trajectory-export` (requires `--conversation`): full trajectory export

**Rationale:** An agent debugging a connection, checking MCP server health, or inspecting aggregate usage needs read-only visibility into the running system without the web UI. These diagnostics let the agent observe build identity, deployment posture, environment, MCP health, and token usage.


---

### REQ-CLI-013: TLS and credential transport

WHEN the client connects over HTTPS
THE SYSTEM SHALL verify the server certificate chain and URL hostname, including for loopback and `.local` hosts,
using Python's system-default trust when no CA bundle is selected,
AND SHALL stop with an actionable error on verification failure without retrying insecurely.

WHEN `--ca-cert FILE` or `PHOENIX_TLS_CA_FILE` selects a PEM trust bundle
THE SYSTEM SHALL use only that bundle for the selected server rather than the default CA roots
AND SHALL retain Python's default certificate verification flags, hostname, validity, and chain checks
AND SHALL enable `X509_STRICT` and `X509_PARTIAL_CHAIN` when Python exposes them
AND SHALL reject an explicitly empty `--ca-cert` and any unreadable or invalid bundle.
`--ca-cert` takes precedence over `PHOENIX_TLS_CA_FILE`, including when the flag is empty.

WHEN `PHOENIX_TLS_INSECURE=1` is set
THE SYSTEM SHALL disable certificate and hostname verification and warn the user.
The client SHALL reject any other nonempty value except `0`, which leaves verification enabled,
AND SHALL reject using a selected CA bundle together with this opt-in.

WHEN the selected URL uses HTTP
THE SYSTEM SHALL refuse a supplied password before any request
AND SHALL refuse to prompt for a password if the server requires authentication.
The client SHALL permit HTTP requests without credentials.

WHEN authenticating with a password, THE SYSTEM SHALL send it in an `Authorization: Bearer` header, not a cookie session.
It SHALL ignore response cookies without parsing or storing them and SHALL NOT send `Cookie` headers.
The same transport and credential policy SHALL apply to ordinary requests, authentication retries, and SSE.
The client SHALL reject URL-embedded credentials, query strings and fragments, SHALL NOT follow redirects,
and SHALL NOT use ambient proxy settings for these connections.
Python's system-default trust may use its `SSL_CERT_FILE` and `SSL_CERT_DIR` environment settings; a selected CA bundle remains exclusive.

**Rationale:** A local-looking hostname does not authenticate its receiver. Passwords and private CA trust must not be redirected or sent to an unverified server by default.
