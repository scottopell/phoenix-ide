#!/usr/bin/env -S uv run
# /// script
# requires-python = ">=3.11"
# dependencies = [
#     "httpx",
#     "httpx-sse",
#     "click",
# ]
# ///
"""Phoenix IDE simple client for LLM agents.

REQ-CLI-001: Single-Shot Execution
REQ-CLI-002: Conversation Management
REQ-CLI-003: Image Support
REQ-CLI-004: Output Format
REQ-CLI-005: SSE Streaming (--poll for fallback)
REQ-CLI-006: Configuration
REQ-CLI-007: Single File Distribution (uv run)
REQ-CLI-008: Model Selection (--model, --list-models)
REQ-CLI-009: Interaction (--respond, --dismiss-question, --dismiss-error, --cancel-steer, --continue)
REQ-CLI-010: Introspection (--diff, --git-status, --usage, --system-prompt, --tasks)
REQ-CLI-011: Discovery (--list-conversations, --search-conversations)
REQ-CLI-012: Platform & Config (--version, --deployment, --env, --mcp-status, --usage-overview, --trajectory-export)
REQ-CLI-013: Verified TLS and credential transport
"""

import base64
import json
import math
import os
import re
import ssl
import sys
import time
from http.cookiejar import CookieJar
from pathlib import Path
from urllib.parse import quote

import click
import httpx
from httpx_sse import SSEError, connect_sse


class PhoenixError(Exception):
    """Phoenix API error."""
    pass


class _NoCookies(CookieJar):
    """The client authenticates with a bearer token, never a cookie session."""

    def extract_cookies(self, response, request):
        pass

    def add_cookie_header(self, request):
        pass

    def set_cookie(self, cookie):
        pass


class _StreamHTTPStatusError(httpx.HTTPStatusError):
    """An HTTP failure from an SSE request, whose body is not inspected."""


class _BufferedHTTPStatusError(httpx.HTTPStatusError):
    def __init__(self, response: httpx.Response, safe_message: str | None):
        super().__init__(f'HTTP {response.status_code}', request=response.request, response=response)
        self.safe_message = safe_message


def _buffer_error_response(response: httpx.Response) -> None:
    if response.is_success:
        return
    message = None
    try:
        if 'authorization' not in response.request.headers:
            body = _bounded_error_body(response)
            if body is not None:
                message = _safe_error_message(body)
    except Exception:
        pass
    _close_error_response(response)
    raise _BufferedHTTPStatusError(response, message) from None


def _bounded_error_body(response: httpx.Response) -> bytes | None:
    if response.headers.get('content-type', '').split(';', 1)[0].strip().lower() != 'application/json':
        return None
    if response.headers.get('content-encoding', 'identity').strip().lower() != 'identity':
        return None
    if response.headers.get('transfer-encoding', 'identity').strip().lower() != 'identity':
        return None
    length = response.headers.get('content-length', '').strip()
    if not length.isascii() or not length.isdigit():
        return None
    significant = length.lstrip('0')
    if len(significant) > 5:
        return None
    expected = int(significant or '0')
    if expected > _MAX_ERROR_BODY_BYTES:
        return None
    if response.is_stream_consumed:
        body = response.content
        return body if len(body) == expected else None
    if not expected:
        return b''

    # HTTPX's documented timeout extension bounds individual socket reads. The
    # deadline additionally stops streams which yield a succession of small chunks.
    timeouts = response.request.extensions.get('timeout')
    if isinstance(timeouts, dict):
        previous_read = timeouts.get('read')
        timeouts['read'] = (min(previous_read, _ERROR_READ_TIMEOUT_SECONDS)
                            if previous_read is not None else _ERROR_READ_TIMEOUT_SECONDS)
    deadline = time.monotonic() + _ERROR_BODY_DEADLINE_SECONDS
    body = bytearray()
    raw = response.iter_raw()
    try:
        for chunk in raw:
            if time.monotonic() > deadline or len(chunk) > expected - len(body):
                return None
            body.extend(chunk)
            if len(body) == expected:
                return bytes(body)
        return None
    finally:
        # Close the transport first; HTTPX's nested iterators can close it again
        # when the raw iterator is finalized.
        _close_error_response(response)
        try:
            raw.close()
        except Exception:
            pass


def _close_error_response(response: httpx.Response) -> None:
    try:
        response.close()
    except Exception:
        pass


def _check_sse_status(response: httpx.Response) -> None:
    if not response.is_success:
        _close_error_response(response)
        raise _StreamHTTPStatusError(
            f'HTTP {response.status_code}', request=response.request, response=response,
        )


def _state_kind(state: object) -> str:
    if isinstance(state, dict):
        value = state.get('type')
        return value if isinstance(value, str) else 'unknown'
    return state if isinstance(state, str) else 'unknown'


def _state_error_message(state: object, fallback: str) -> str:
    if not isinstance(state, dict):
        return fallback
    failure = state.get('failure')
    if isinstance(failure, dict) and isinstance(failure.get('message'), str):
        return failure['message']
    message = state.get('message')
    return message if isinstance(message, str) else fallback


def _question_request_identity(request_id: str | None) -> dict:
    if request_id is None:
        return {}
    if not isinstance(request_id, str) or not request_id.strip():
        raise click.UsageError("Pending question request_id must be a non-empty string.")
    return {"request_id": request_id}


def _resolve_api_url(api_url: str | None) -> str:
    if api_url is not None:
        return api_url
    env_url = os.environ.get('PHOENIX_API_URL')
    if env_url:
        return env_url
    raise PhoenixError('Specify the server with --api-url or PHOENIX_API_URL; no server is selected automatically.')


def _tls_verify(ca_file: str | None) -> bool | ssl.SSLContext:
    insecure = os.environ.get('PHOENIX_TLS_INSECURE', '')
    if insecure not in ('', '0', '1'):
        raise PhoenixError("PHOENIX_TLS_INSECURE must be 1 to disable TLS verification, or 0 to verify.")
    if ca_file is None:
        ca_file = os.environ.get('PHOENIX_TLS_CA_FILE') or None
    elif not ca_file:
        raise PhoenixError("--ca-cert must not be empty.")
    if insecure == '1':
        if ca_file:
            raise PhoenixError("Choose a CA file or PHOENIX_TLS_INSECURE=1, not both.")
        return False
    try:
        context = ssl.create_default_context(cafile=ca_file) if ca_file else ssl.create_default_context()
        for name in ('VERIFY_X509_STRICT', 'VERIFY_X509_PARTIAL_CHAIN'):
            context.verify_flags |= getattr(ssl, name, 0)
        return context
    except (OSError, ssl.SSLError, ValueError) as e:
        source = f"CA file {ca_file!r}" if ca_file else "system trust"
        raise PhoenixError(f"Cannot load TLS {source}: {e}") from e


def _validate_url_authority(base_url: str) -> None:
    match = re.match(r'^https?://([^/?#]*)', base_url, re.IGNORECASE)
    if not match:
        raise PhoenixError("API URL must be an HTTP(S) URL with a host.")
    authority = match.group(1)
    if '@' in authority:
        raise PhoenixError("API URL must not contain credentials.")
    if authority.startswith('['):
        closing = authority.find(']')
        if closing < 0:
            raise PhoenixError("Invalid API URL authority.")
        suffix = authority[closing + 1:]
        if suffix and not suffix.startswith(':'):
            raise PhoenixError("Invalid API URL authority.")
        port = suffix[1:] if suffix else None
    else:
        port = authority.rsplit(':', 1)[1] if ':' in authority else None
    if port is not None:
        if not port or not port.isascii() or not port.isdigit():
            raise PhoenixError("API URL port must be a number between 1 and 65535.")
        significant = port.lstrip('0')
        if not significant:
            raise PhoenixError("API URL port 0 is not allowed; use a port between 1 and 65535.")
        if len(significant) > 5 or int(significant) > 65535:
            raise PhoenixError("API URL port must be between 1 and 65535.")


def _validate_password_header(password: str) -> None:
    if (password and (password[-1] in ' \t' or
            any(not (char == '\t' or ' ' <= char <= '~') for char in password))):
        raise PhoenixError("Password contains characters that cannot be sent in an HTTP Authorization header.")


class PhoenixClient:
    def __init__(self, base_url: str, password: str | None = None, ca_file: str | None = None):
        _validate_url_authority(base_url)
        try:
            url = httpx.URL(base_url)
        except (httpx.InvalidURL, ValueError) as e:
            raise PhoenixError("Invalid API URL.") from e
        if (url.scheme not in ('http', 'https') or not url.host or url.userinfo
                or '?' in base_url or '#' in base_url):
            raise PhoenixError("API URL must be an HTTP(S) URL without credentials, query, or fragment.")
        self.base_url = str(url).rstrip('/')
        self.scheme = url.scheme
        self.password = password
        self.verify = _tls_verify(ca_file)
        self.http = self._new_http_client(timeout=30.0)

    def _new_http_client(self, timeout: float | httpx.Timeout, *, for_sse: bool = False) -> httpx.Client:
        return httpx.Client(
            timeout=timeout, headers={'Accept-Encoding': 'identity', **self._auth_headers()}, verify=self.verify,
            follow_redirects=False, trust_env=False, cookies=_NoCookies(),
            event_hooks={'response': [_check_sse_status if for_sse else _buffer_error_response]},
        )

    def _require_password_transport(self):
        if self.scheme != 'https':
            raise PhoenixError("Refusing to send a password over HTTP, even to localhost. Use HTTPS.")

    def _auth_headers(self) -> dict:
        """Auth headers for API clients. The server authenticates non-browser
        clients via `Authorization: Bearer <password>`; the phoenix-auth cookie
        holds an opaque server-minted session token, not the password, so it is
        not a usable client credential. Empty when no password is configured,
        preserving the auth-disabled/dev case."""
        if not self.password:
            return {}
        self._require_password_transport()
        _validate_password_header(self.password)
        return {"Authorization": f"Bearer {self.password}"}

    def check_auth(self) -> dict:
        """Check auth status. Returns { auth_required, authenticated }."""
        resp = self.http.get(f"{self.base_url}/api/auth/status")
        resp.raise_for_status()
        return resp.json()

    def ensure_authenticated(self):
        """Check if auth is required and we're authenticated. Prompt if needed."""
        status = self.check_auth()
        if not status.get('auth_required', False):
            return  # No auth needed
        if status.get('authenticated', False):
            return  # Already authenticated (Bearer password header worked)

        # Auth required but not authenticated
        if self.password:
            # Password was provided but didn't work
            raise PhoenixError(
                "Authentication failed: incorrect password. "
                "Check PHOENIX_PASSWORD or --password value."
            )
        # No password provided -- prompt
        self._require_password_transport()
        import getpass
        pw = getpass.getpass("Phoenix password: ")
        self.password = pw
        self.http.close()
        self.http = self._new_http_client(timeout=30.0)
        # Verify
        status = self.check_auth()
        if not status.get('authenticated', False):
            raise PhoenixError("Authentication failed: incorrect password.")

    def get_conversation(self, id_or_slug: str) -> dict:
        """Get conversation by ID or slug."""
        encoded = quote(id_or_slug, safe='')
        # Try as slug first. Only fall through to the ID lookup on a 404
        # (slug not found); let other errors — connection failures, 5xx,
        # malformed JSON — propagate so the caller sees the real cause
        # instead of a misleading "not found" from the ID path.
        try:
            resp = self.http.get(
                f"{self.base_url}/api/conversations/by-slug/{encoded}"
            )
        except _BufferedHTTPStatusError as e:
            if e.response.status_code != 404:
                raise
            resp = e.response
        if resp.status_code == 200:
            return resp.json()['conversation']
        if resp.status_code != 404:
            resp.raise_for_status()

        # Try as ID
        resp = self.http.get(f"{self.base_url}/api/conversations/{encoded}")
        resp.raise_for_status()
        return resp.json()['conversation']

    def get_models(self) -> dict:
        """Get available models."""
        resp = self.http.get(f"{self.base_url}/api/models")
        resp.raise_for_status()
        return resp.json()

    def get_projects(self) -> list[dict]:
        """Get all projects."""
        resp = self.http.get(f"{self.base_url}/api/projects")
        resp.raise_for_status()
        return resp.json().get('projects', [])

    def list_conversations(self) -> list[dict]:
        """List all non-archived conversations."""
        resp = self.http.get(f"{self.base_url}/api/conversations")
        resp.raise_for_status()
        return resp.json().get('conversations', [])

    def search_conversations(self, query: str, limit: int | None = None) -> list[dict]:
        """Search conversation contents; returns hits with slug, snippet, score."""
        if limit is not None and limit < 0:
            raise PhoenixError("Search limit must be non-negative.")
        params: dict = {"q": query}
        if limit is not None:
            params["limit"] = limit
        resp = self.http.get(
            f"{self.base_url}/api/conversations/search", params=params
        )
        resp.raise_for_status()
        return resp.json().get('hits', [])


    def respond_to_question(
        self, conv_id: str, answers: dict[str, str], request_id: str | None = None
    ) -> dict:
        """Answer a pending user question (AwaitingUserResponse state)."""
        payload = {"answers": answers, **_question_request_identity(request_id)}
        resp = self.http.post(
            f"{self.base_url}/api/conversations/{conv_id}/respond",
            json=payload,
        )
        resp.raise_for_status()
        return resp.json()

    def dismiss_question(self, conv_id: str, request_id: str | None = None) -> dict:
        """Dismiss a pending user question without answering."""
        payload = _question_request_identity(request_id)
        resp = self.http.post(
            f"{self.base_url}/api/conversations/{conv_id}/dismiss-question",
            **({"json": payload} if payload else {}),
        )
        resp.raise_for_status()
        return resp.json()

    def dismiss_error(self, conv_id: str) -> dict:
        """Dismiss a user-resumable error, returning the conversation to Idle."""
        resp = self.http.post(
            f"{self.base_url}/api/conversations/{conv_id}/dismiss-error"
        )
        resp.raise_for_status()
        return resp.json()

    def cancel_steering(self, conv_id: str, message_id: str) -> None:
        """Cancel a queued steering message."""
        encoded = quote(message_id, safe='')
        resp = self.http.delete(
            f"{self.base_url}/api/conversations/{conv_id}/steering-queue/{encoded}"
        )
        resp.raise_for_status()

    def continue_conversation(
        self, conv_id: str, handoff: str, message_id: str | None = None
    ) -> dict:
        """Continue a context-exhausted conversation with a handoff message.

        Creates (or returns the existing) successor conversation. The parent
        must be in ContextExhausted state; otherwise the server returns 409.
        Returns {conversation_id, slug?, status, error?} where status is one
        of accepted | dispatch_failed | already_exists.
        """
        import uuid
        payload = {
            "handoff": handoff,
            "message_id": message_id or str(uuid.uuid4()),
        }
        resp = self.http.post(
            f"{self.base_url}/api/conversations/{conv_id}/continue",
            json=payload,
        )
        resp.raise_for_status()
        return resp.json()


    def get_diff(self, conv_id: str) -> dict:
        """Worktree diff against the conversation's base branch."""
        resp = self.http.get(f"{self.base_url}/api/conversations/{conv_id}/diff")
        resp.raise_for_status()
        return resp.json()

    def get_git_status(self, conv_id: str) -> dict:
        """Git status snapshot for the conversation's worktree."""
        resp = self.http.get(
            f"{self.base_url}/api/conversations/{conv_id}/git-status"
        )
        resp.raise_for_status()
        return resp.json()

    def get_usage(self, conv_id: str) -> dict:
        """Token usage totals for a conversation (own + root rollup)."""
        resp = self.http.get(f"{self.base_url}/api/conversations/{conv_id}/usage")
        resp.raise_for_status()
        return resp.json()

    def get_system_prompt(self, conv_id: str) -> dict:
        """Inspect the prompt; ordinary previews use current files and the full native registry.

        Live-only instructions, including shared-worktree precautions and approved
        Explore directions, may be absent. Live turn and grace requests may differ.
        """
        resp = self.http.get(
            f"{self.base_url}/api/conversations/{conv_id}/system-prompt"
        )
        resp.raise_for_status()
        return resp.json()

    def get_tasks(self, conv_id: str) -> dict:
        """Task files in the conversation's working directory."""
        resp = self.http.get(f"{self.base_url}/api/conversations/{conv_id}/tasks")
        resp.raise_for_status()
        return resp.json()

    def get_version(self) -> dict:
        """Server build version and git SHA."""
        resp = self.http.get(f"{self.base_url}/api/version")
        resp.raise_for_status()
        return resp.json()

    def get_deployment(self) -> dict:
        """Deployment info: build, network, TLS, log, ownership, locality."""
        resp = self.http.get(f"{self.base_url}/api/deployment")
        resp.raise_for_status()
        return resp.json()

    def get_about_resources(self) -> dict:
        """Live resource usage sample (CPU, memory, handles)."""
        resp = self.http.get(f"{self.base_url}/api/about/resources")
        resp.raise_for_status()
        return resp.json()

    def get_deployment_disk(self) -> dict:
        """On-disk locations with sizes (database, logs, TLS, worktrees)."""
        resp = self.http.get(f"{self.base_url}/api/deployment/disk")
        resp.raise_for_status()
        return resp.json()

    def get_env(self) -> dict:
        """Server environment info (home dir)."""
        resp = self.http.get(f"{self.base_url}/api/env")
        resp.raise_for_status()
        return resp.json()

    def get_mcp_status(self) -> dict:
        """Status of all connected MCP servers."""
        resp = self.http.get(f"{self.base_url}/api/mcp/status")
        resp.raise_for_status()
        return resp.json()

    def get_usage_overview(self) -> dict:
        """Aggregate token usage across all conversations."""
        resp = self.http.get(f"{self.base_url}/api/usage")
        resp.raise_for_status()
        return resp.json()

    def trajectory_export(self, conv_id: str) -> dict:
        """Full trajectory export for a conversation (messages + tool calls)."""
        resp = self.http.get(
            f"{self.base_url}/api/analytics/conversation/{conv_id}/trajectory-export"
        )
        resp.raise_for_status()
        return resp.json()

    def create_conversation(self, cwd: str, text: str, images: list[dict], model: str | None = None,
                            access_plan: str | None = None) -> dict:
        """Create new conversation with initial message."""
        import uuid
        selected_model = model or self.get_models().get("default")
        if not selected_model:
            raise RuntimeError("server did not advertise a default model")
        payload = {
            "cwd": cwd,
            "model": selected_model,
            "text": text,
            "images": images,
            "message_id": str(uuid.uuid4()),
        }
        if access_plan:
            payload["access_plan"] = access_plan
        resp = self.http.post(
            f"{self.base_url}/api/conversations/new",
            json=payload
        )
        resp.raise_for_status()
        return resp.json()['conversation']

    def send_message(self, conv_id: str, text: str, images: list[dict]) -> None:
        """Send chat message."""
        import uuid
        resp = self.http.post(
            f"{self.base_url}/api/conversations/{conv_id}/chat",
            json={"text": text, "images": images, "message_id": str(uuid.uuid4())}
        )
        resp.raise_for_status()

    def get_messages(self, conv_id: str, after_sequence: int = 0) -> dict:
        """Get conversation with messages."""
        params = {}
        if after_sequence:
            params["after_sequence"] = after_sequence
        resp = self.http.get(
            f"{self.base_url}/api/conversations/{conv_id}",
            params=params
        )
        resp.raise_for_status()
        return resp.json()

    def stream_until_complete(self, conv_id: str, timeout: float) -> dict:
        """Stream SSE events until conversation is idle or error."""
        url = f"{self.base_url}/api/conversations/{conv_id}/stream"
        messages = []
        conversation = None
        start_time = time.monotonic()

        # SSE read timeout must be generous — the server may not send events
        # for 30+ seconds during tool execution. The overall timeout is enforced
        # by checking elapsed time after each event.
        sse_timeout = httpx.Timeout(
            connect=10.0,
            read=max(timeout, 60.0),  # at least 60s between events
            write=10.0,
            pool=10.0,
        )

        with self._new_http_client(timeout=sse_timeout, for_sse=True) as client:
            with connect_sse(client, "GET", url) as event_source:
                try:
                    event_source.response.raise_for_status()
                except httpx.HTTPStatusError as e:
                    raise _StreamHTTPStatusError(
                        f'HTTP {e.response.status_code}', request=e.request, response=e.response,
                    ) from None
                for event in event_source.iter_sse():
                    # Check overall timeout
                    elapsed = time.monotonic() - start_time
                    if elapsed > timeout:
                        raise PhoenixError(f"Timeout after {timeout:.0f}s")

                    try:
                        data = json.loads(event.data) if event.data else {}
                    except json.JSONDecodeError:
                        click.echo(f"Warning: malformed SSE event: {event.data[:100]}", err=True)
                        continue

                    if event.event == "init":
                        messages = data.get('messages', [])
                        conversation = data.get('conversation')
                        state = conversation.get('state') if isinstance(conversation, dict) else None
                        state_kind = _state_kind(state)
                        if state_kind == 'recoverable_continuation_failure':
                            raise PhoenixError(
                                _state_error_message(state, 'Continuation summary failed')
                            )
                        if state_kind == 'error':
                            raise PhoenixError(_state_error_message(state, 'Unknown error'))
                        if state_kind == 'context_exhausted':
                            return {'conversation': conversation, 'messages': messages}
                        # needs_action states: return control immediately so the
                        # agent can --respond/--dismiss-question instead of hanging.
                        if state_kind in ('awaiting_user_response', 'awaiting_task_approval'):
                            return {'conversation': conversation, 'messages': messages}

                    elif event.event == "message":
                        msg = data.get('message')
                        if msg:
                            messages.append(msg)

                    elif event.event == "state_change":
                        state = data.get('state')
                        state_kind = _state_kind(state)
                        display_state = data.get('display_state')

                        if state_kind == 'error':
                            raise PhoenixError(_state_error_message(state, 'Unknown error'))

                        if state_kind == 'recoverable_continuation_failure':
                            raise PhoenixError(
                                _state_error_message(state, 'Continuation summary failed')
                            )

                        if state_kind == 'context_exhausted':
                            summary = state.get('summary', '') if isinstance(state, dict) else ''
                            click.echo(f"Context exhausted: {summary}", err=True)
                            return {
                                'conversation': conversation,
                                'messages': messages
                            }

                        # AwaitingUserResponse and AwaitingTaskApproval are
                        # needs_action states: the server pauses here WITHOUT
                        # emitting agent_done (display_state is needs_action,
                        # not terminal). Return control so a synchronous agent
                        # can issue --respond/--dismiss-question (or the
                        # deferred --approve-task) instead of hanging until the
                        # timeout.
                        if state_kind in ('awaiting_user_response', 'awaiting_task_approval'):
                            return {
                                'conversation': conversation,
                                'messages': messages
                            }

                        # Idle is the normal terminal state. The server emits
                        # agent_done on the idle transition, but treat an idle
                        # state_change as terminal too so a missed agent_done
                        # (race, reconnect) doesn't hang until the timeout.
                        if state_kind == 'idle':
                            return {
                                'conversation': conversation,
                                'messages': messages
                            }

                        # Terminal display state also signals completion
                        if display_state == 'terminal':
                            return {
                                'conversation': conversation,
                                'messages': messages
                            }

                    elif event.event == "agent_done":
                        return {
                            'conversation': conversation,
                            'messages': messages
                        }

                    elif event.event == "error":
                        raise PhoenixError(data.get('message', 'Unknown error'))

        # If we exit the loop without agent_done, fetch final state
        return self.get_messages(conv_id)

    def poll_until_complete(self, conv_id: str, timeout: float, interval: float) -> dict:
        """Poll until conversation is idle or error."""
        start = time.time()
        last_sequence = 0

        while time.time() - start < timeout:
            data = self.get_messages(conv_id, last_sequence)
            state = data['conversation']['state']
            state_kind = _state_kind(state)

            if state_kind == 'idle':
                return self.get_messages(conv_id)
            elif state_kind in ('awaiting_user_response', 'awaiting_task_approval'):
                # needs_action states: the server pauses without agent_done.
                # Return control so the agent can issue --respond etc.
                return self.get_messages(conv_id)
            elif state_kind == 'error':
                raise PhoenixError(_state_error_message(state, 'Unknown error'))
            elif state_kind == 'recoverable_continuation_failure':
                raise PhoenixError(
                    _state_error_message(state, 'Continuation summary failed')
                )
            elif state_kind == 'context_exhausted':
                return self.get_messages(conv_id)

            # Update last_sequence for next poll
            if data['messages']:
                last_sequence = max(m['sequence_id'] for m in data['messages'])

            time.sleep(interval)

        raise PhoenixError(f"Timeout after {timeout} seconds")

    def wait_for_response(self, conv_id: str, timeout: float, interval: float, use_polling: bool) -> dict:
        """Wait for response using SSE (default) or polling."""
        if use_polling:
            return self.poll_until_complete(conv_id, timeout, interval)
        else:
            return self.stream_until_complete(conv_id, timeout)


def encode_image(path: str) -> dict:
    """Read and base64-encode an image file."""
    p = Path(path)

    suffix = p.suffix.lower()
    media_types = {
        '.png': 'image/png',
        '.jpg': 'image/jpeg',
        '.jpeg': 'image/jpeg',
        '.gif': 'image/gif',
        '.webp': 'image/webp',
    }
    media_type = media_types.get(suffix)
    if not media_type:
        raise click.ClickException(f"Unsupported image format: {suffix}")

    try:
        data = p.read_bytes()
    except OSError as e:
        raise click.ClickException(f"Cannot read image {path!r}: {e}") from e
    encoded = base64.b64encode(data).decode('ascii')

    return {
        "data": encoded,
        "media_type": media_type
    }


def format_response(data: dict) -> str:
    """Format conversation response for LLM comprehension."""
    lines = []

    for msg in data['messages']:
        msg_type = msg['message_type']
        content = msg['content']

        if msg_type == 'user':
            lines.append("=== USER ===")
            if isinstance(content, dict):
                lines.append(content.get('text', ''))
                if content.get('images'):
                    lines.append(f"[{len(content['images'])} image(s) attached]")
            else:
                lines.append(str(content))

        elif msg_type == 'agent':
            lines.append("=== AGENT ===")
            if isinstance(content, list):
                for block in content:
                    if isinstance(block, dict):
                        if block.get('type') == 'text':
                            lines.append(block.get('text', ''))
                        elif block.get('type') == 'tool_use':
                            lines.append(f"\n--- TOOL USE: {block.get('name', 'unknown')} ---")
                            lines.append(f"Input: {block.get('input', {})}")
            else:
                lines.append(str(content))

        elif msg_type == 'tool':
            lines.append("--- TOOL RESULT ---")
            if isinstance(content, dict):
                result = content.get('content', content.get('result', str(content)))
                lines.append(str(result))
            else:
                lines.append(str(content))

        elif msg_type == 'system':
            lines.append("=== SYSTEM ===")
            if isinstance(content, dict):
                lines.append(content.get('text', str(content)))
            else:
                lines.append(str(content))

        elif msg_type == 'error':
            lines.append("=== ERROR ===")
            if isinstance(content, dict):
                lines.append(content.get('message', str(content)))
            else:
                lines.append(str(content))

        elif msg_type == 'continuation':
            lines.append("=== CONTEXT EXHAUSTED ===")
            if isinstance(content, dict):
                lines.append(content.get('text', str(content)))
            else:
                lines.append(str(content))

        lines.append("")

    return "\n".join(lines)


def _is_stdout_tty() -> bool:
    return sys.stdout.isatty()


def _print_json(data: object) -> None:
    """Pretty-print JSON for humans (tty) or compact for pipes/agents."""
    if _is_stdout_tty():
        print(json.dumps(data, indent=2, sort_keys=False))
    else:
        print(json.dumps(data, sort_keys=False, separators=(',', ':')))


def _state_str(state: object) -> str:
    """Render a conversation state (string or {type: ...} dict) as a token."""
    if isinstance(state, dict):
        return str(state.get('type') or state.get('kind') or 'unknown')
    return str(state) if state else 'unknown'


def print_conversations_table(conversations: list[dict]) -> None:
    """Compact one-line-per-conversation listing."""
    if not conversations:
        click.echo("No conversations found.")
        return
    for c in conversations:
        slug = c.get('slug') or c['id']
        title = c.get('title') or slug
        state = _state_str(c.get('state'))
        model = c.get('model') or ''
        archived = ' (archived)' if c.get('archived') else ''
        click.echo(f"  {slug:32s} [{state:18s}] {model:20s} {title}{archived}")


def print_search_hits(hits: list[dict]) -> None:
    """Compact search result listing: slug, score, snippet, provenance, ids."""
    if not hits:
        click.echo("No matches found.")
        return
    for h in hits:
        slug = h.get('slug') or h.get('conversation_id')
        score = h.get('score', 0.0)
        snippet = (h.get('snippet') or '').replace('\n', ' ')
        # The server already bounds the snippet (retrieval.rs bounds to 240);
        # do not truncate further, or the matching term may be cut.
        archived = ' (archived)' if h.get('archived') else ''
        # Provenance so an agent can assess the hit: message type and when.
        msg_type = h.get('message_type') or ''
        created_at = h.get('created_at') or ''
        prov = f" [{msg_type}" if msg_type else ''
        if created_at:
            prov += f" {created_at}" if msg_type else f" [{created_at}"
        # Exact identifiers so automation can correlate the result with its
        # exact transcript entry. Emit the full conversation_id and message_id
        # (not the slug / a truncated id), matching ConversationContentSource.
        conv_id = h.get('conversation_id') or ''
        msg_id = h.get('message_id') or ''
        ids = []
        if conv_id:
            ids.append(f"conv={conv_id}")
        if msg_id:
            ids.append(f"msg={msg_id}")
        if ids:
            prov += ' ' + ' '.join(ids) if prov else ' [' + ' '.join(ids)
        if prov:
            prov += ']'
        click.echo(f"  {slug:32s} {score:6.2f}  {snippet}{prov}{archived}")


def print_diff(diff: dict) -> None:
    """Delimited worktree diff: committed + uncommitted sections."""
    click.echo(f"=== DIFF (comparator: {diff.get('comparator', '?')}) ===")
    click.echo(f"Label: {diff.get('label', '')}  Kind: {diff.get('kind', '')}")
    if diff.get('pr_number') is not None:
        click.echo(f"PR: #{diff['pr_number']}")
    if diff.get('checkout_status') is not None:
        click.echo(f"Checkout: {_render_checkout_status(diff['checkout_status'])}")
    commit_log = diff.get('commit_log') or ''
    if commit_log:
        click.echo("--- COMMIT LOG ---")
        click.echo(commit_log)
    committed = diff.get('committed_diff') or ''
    if committed:
        click.echo("--- COMMITTED DIFF ---")
        click.echo(committed)
    uncommitted = diff.get('uncommitted_diff') or ''
    if uncommitted:
        click.echo("--- UNCOMMITTED DIFF ---")
        click.echo(uncommitted)
    # Truncation flags so an agent knows the diff was capped.
    if diff.get('committed_truncated_kib') is not None:
        sat = ' (saturated, >=lower bound)' if diff.get('committed_saturated') else ''
        click.echo(
            f"[committed diff truncated: {diff['committed_truncated_kib']} KiB total{sat}]"
        )
    if diff.get('uncommitted_truncated_kib') is not None:
        sat = ' (saturated, >=lower bound)' if diff.get('uncommitted_saturated') else ''
        click.echo(
            f"[uncommitted diff truncated: {diff['uncommitted_truncated_kib']} KiB total{sat}]"
        )


def _render_checkout_status(cs: object) -> str:
    """Render a CheckoutStatus tagged enum, including remote relationship."""
    if not isinstance(cs, dict):
        return str(cs) if cs else ''
    kind = cs.get('kind', 'unknown')
    if kind == 'named_branch':
        base = f"branch={cs.get('branch_name', '?')}@{cs.get('head_oid', '?')}"
        rs = cs.get('remote_status')
        if isinstance(rs, dict):
            rkind = rs.get('kind', '')
            if rkind in ('tracked', 'matching'):
                base += f"  {rkind}:{rs.get('remote_ref', '?')} +{rs.get('ahead', 0)}/-{rs.get('behind', 0)}"
            elif rkind == 'no_known':
                base += "  no-upstream"
            elif rkind == 'unavailable':
                base += f"  upstream-unavailable({rs.get('reason', '?')})"
        return base
    if kind == 'detached':
        base = f"detached@{cs.get('head_oid', '?')}"
        refs = cs.get('pointing_refs') or []
        if refs:
            base += f"  refs={','.join(refs)}"
        return base
    if kind == 'unborn':
        return f"unborn({cs.get('branch_name') or '?'})"
    if kind == 'unavailable':
        reason = cs.get('reason') or ''
        return f"unavailable({reason})" if reason else "unavailable"
    return kind


def _render_changed_path(p: dict) -> str:
    """Render a GitChangedPath tagged enum (kind: ordinary/renamed/copied/untracked/unmerged)."""
    kind = p.get('kind', 'unknown')
    path = p.get('path', '')
    if kind == 'ordinary':
        idx = p.get('index_status', '')
        wt = p.get('worktree_status', '')
        return f"{path}  [index={idx} worktree={wt}]"
    if kind == 'renamed':
        return f"{p.get('previous_path', '')} -> {path}  [worktree={p.get('worktree_status', '')}]"
    if kind == 'copied':
        return f"{p.get('source_path', '')} => {path}  [worktree={p.get('worktree_status', '')}]"
    if kind == 'untracked':
        return f"{path}  [untracked]"
    if kind == 'unmerged':
        idx = p.get('index_status', '')
        wt = p.get('worktree_status', '')
        return f"{path}  [unmerged index={idx} worktree={wt}]"
    return f"{path}  [{kind}]"


def print_git_status(gs: dict) -> None:
    """Delimited git status snapshot."""
    kind = gs.get('kind', 'snapshot')
    click.echo(f"=== GIT STATUS ({kind}) ===")
    if kind == 'non_git':
        click.echo("Not a git repository.")
        return
    if kind == 'unavailable':
        click.echo(f"Unavailable: {gs.get('reason', 'unknown')}")
        if gs.get('checkout_status') is not None:
            click.echo(f"  checkout: {_render_checkout_status(gs['checkout_status'])}")
        return
    # snapshot
    counts = gs.get('counts') or {}
    click.echo(
        f"Changed: {counts.get('changed_paths', 0)}  "
        f"Staged: {counts.get('staged_paths', 0)}  "
        f"Unstaged: {counts.get('unstaged_paths', 0)}  "
        f"Untracked: {counts.get('untracked_paths', 0)}  "
        f"Conflicted: {counts.get('conflicted_paths', 0)}"
    )
    if gs.get('checkout_status') is not None:
        click.echo(f"Checkout: {_render_checkout_status(gs['checkout_status'])}")
    for p in gs.get('changed_paths') or []:
        click.echo(f"  {_render_changed_path(p)}")


def print_tasks(tasks: list[dict]) -> None:
    """Compact task-file listing, including the on-disk path."""
    if not tasks:
        click.echo("No tasks found.")
        return
    for t in tasks:
        click.echo(
            f"  {t.get('id', ''):6s} [{t.get('status', ''):12s}] "
            f"pri={t.get('priority', ''):4s} {t.get('slug', '')}"
        )
        # TaskEntry always carries the absolute path to the task file;
        # print it so callers can locate the file (especially when task
        # discovery uses a non-default directory).
        if t.get('path'):
            click.echo(f"    path: {t['path']}")
        if t.get('conversation_slug'):
            click.echo(f"    owner: {t['conversation_slug']}")


def parse_kv_pairs(pairs: tuple[str, ...]) -> dict[str, str]:
    """Parse repeated --flag KEY=VALUE options into a dict.

    Splits on the LAST '=' so the key (question text) can contain '=' — e.g.
    --respond 'Is 2+2=4?=yes' → key='Is 2+2=4?', value='yes'. A value
    containing '=' cannot be expressed this way; for that, use --respond-json
    with a JSON object of {question: answer}, which is fully unambiguous.
    """
    out: dict[str, str] = {}
    for pair in pairs:
        if '=' not in pair:
            raise click.UsageError(f"Expected KEY=VALUE, got: {pair!r}")
        key, _, value = pair.rpartition('=')
        key = key.strip()
        if not key:
            raise click.UsageError(f"Empty key in: {pair!r}")
        out[key] = value
    return out


def format_model_access_plans(model: dict) -> str:
    """Model's access plans, default first and starred: ``codex*, openai``."""
    default = model.get('default_access_plan')
    plans = [route.get('plan') for route in model.get('access_plans') or [] if route.get('plan')]
    if not plans:
        return ""
    if default in plans:
        plans.remove(default)
        plans.insert(0, default)
    return ", ".join(f"{plan}*" if plan == default else plan for plan in plans)


@click.command()
@click.argument('message', required=False)
@click.option('-c', '--conversation', envvar='PHOENIX_CONVERSATION',
              help='Conversation ID or slug to continue')
@click.option('-d', '--directory', type=click.Path(exists=True),
              help='Working directory for new conversation')
@click.option('-i', '--image', 'images', multiple=True, type=click.Path(exists=True),
              help='Image file to attach (can be repeated)')
@click.option('-m', '--model', default=None,
              help='Model ID for new conversations (e.g. claude-4.5-sonnet)')
@click.option('--access-plan', 'access_plan', default=None, metavar='NAME',
              help='Access plan for new conversations (see --list-models)')
@click.option('--list-models', is_flag=True, help='List available models and exit')
@click.option('--list-projects', is_flag=True, help='List projects and exit')
# Discovery (REQ-CLI-011)
@click.option('--list-conversations', is_flag=True,
              help='List all conversations and exit')
@click.option('--search-conversations', 'search_conversations', metavar='QUERY', default=None,
              help='Search conversation contents by QUERY and exit')
@click.option('--search-limit', type=int, default=None,
              help='Max hits for --search-conversations (server caps 1-20, default 10)')
# Interaction (REQ-CLI-009) -- require --conversation
@click.option('--respond', 'respond', multiple=True, metavar='KEY=VALUE',
              help='Answer a pending user question (repeatable). Requires --conversation')
@click.option('--respond-json', 'respond_json', default=None,
              metavar='JSON',
              help='Answer a pending user question with a JSON object of {question: answer}. '
                   'Unambiguous for keys/values containing =. Requires --conversation')
@click.option('--dismiss-question', is_flag=True,
              help='Dismiss a pending user question. Requires --conversation')
@click.option('--dismiss-error', is_flag=True,
              help='Dismiss a user-resumable error. Requires --conversation')
@click.option('--cancel-steer', 'cancel_steer', metavar='MSG_ID', default=None,
              help='Cancel a queued steering message by id. Requires --conversation')
@click.option('--continue', 'continue_conv', is_flag=True,
              help='Continue a context-exhausted conversation with a handoff. The handoff text '
                   'comes from MESSAGE or stdin. Requires --conversation')
# Introspection (REQ-CLI-010) -- require --conversation
@click.option('--diff', is_flag=True,
              help='Print the worktree diff for --conversation and exit')
@click.option('--git-status', is_flag=True,
              help='Print the git status for --conversation and exit')
@click.option('--usage', is_flag=True,
              help='Print token usage for --conversation and exit')
@click.option('--system-prompt', is_flag=True,
              help='Print the system prompt preview for --conversation; ordinary previews may omit live-only instructions and differ from live turn or grace requests')
@click.option('--tasks', is_flag=True,
              help='Print task files for --conversation and exit')
# Platform & config (REQ-CLI-012)
@click.option('--version', 'show_version', is_flag=True,
              help='Print server version and exit')
@click.option('--deployment', is_flag=True,
              help='Print deployment info and exit')
@click.option('--env', 'show_env', is_flag=True,
              help='Print server environment info and exit')
@click.option('--mcp-status', is_flag=True,
              help='Print MCP server status and exit')
@click.option('--usage-overview', is_flag=True,
              help='Print aggregate token usage across all conversations and exit')
@click.option('--trajectory-export', is_flag=True,
              help='Print full trajectory export for --conversation and exit')
@click.option('--api-url', default=None,
              help='Required server URL (or set PHOENIX_API_URL); no automatic discovery')
@click.option('--timeout', default=600, help='Timeout in seconds')
@click.option('--poll-interval', default=1.0, help='Polling interval in seconds (with --poll)')
@click.option('--poll', is_flag=True, help='Use polling instead of SSE streaming')
@click.option('--password', envvar='PHOENIX_PASSWORD', default=None,
              help='Password for authenticated HTTPS access (or set PHOENIX_PASSWORD)')
@click.option('--ca-cert', 'ca_file', envvar='PHOENIX_TLS_CA_FILE', default=None,
              metavar='FILE', help='Trust only this CA bundle (or set PHOENIX_TLS_CA_FILE); HTTPS still verifies hostnames')
def main(message, conversation, directory, images, model, access_plan, list_models, list_projects, list_conversations, search_conversations, search_limit, respond, respond_json, dismiss_question, dismiss_error, cancel_steer, continue_conv, diff, git_status, usage, system_prompt, tasks, show_version, deployment, show_env, mcp_status, usage_overview, trajectory_export, api_url, timeout, poll_interval, poll, password, ca_file):
    """Send a message to Phoenix IDE and wait for response.

    Uses SSE (Server-Sent Events) for real-time streaming by default.
    Use --poll for polling fallback mode.

    HTTPS verifies certificates and hostnames, including localhost and .local.
    Select a private CA with --ca-cert or PHOENIX_TLS_CA_FILE. For disposable
    development only, PHOENIX_TLS_INSECURE=1 disables certificate and hostname
    checks, exposing traffic to impostors. Passwords are refused over HTTP.

    Examples (set PHOENIX_API_URL or pass --api-url for each invocation):

        # List available models
        phoenix-client.py --list-models

        # List projects
        phoenix-client.py --list-projects

        # New conversation with specific model
        phoenix-client.py -m claude-4.5-sonnet "Analyze this project"

        # New conversation in current directory
        phoenix-client.py "List the files here"

        # Continue existing conversation
        phoenix-client.py -c monday-morning-blue-river "Now create a README"

        # With image
        phoenix-client.py -i screenshot.png "What's this error?"

        # Use polling instead of SSE
        phoenix-client.py --poll "Hello"
    """
    # Validate conversation-required flags before contacting the server.
    # Otherwise a missing -c with an unreachable server reports a connection
    # error instead of the usage error the contract requires.
    needs_conv = (
        respond
        or respond_json is not None
        or dismiss_question
        or dismiss_error
        or cancel_steer is not None
        or continue_conv
        or diff
        or git_status
        or usage
        or system_prompt
        or tasks
        or trajectory_export
    )
    if needs_conv and not conversation:
        raise click.UsageError("this option requires --conversation.")

    # Validate cross-family flag conflicts before any dispatch. Platform
    # flags and conversation-scoped flags are mutually exclusive (one runs
    # pre/around auth, the other post-auth against a conversation), and
    # combining them silently drops one.
    conv_scoped_flags = [
        ('--respond', respond),
        ('--respond-json', respond_json is not None),
        ('--dismiss-question', dismiss_question),
        ('--dismiss-error', dismiss_error),
        ('--cancel-steer', cancel_steer is not None),
        ('--continue', continue_conv),
        ('--diff', diff),
        ('--git-status', git_status),
        ('--usage', usage),
        ('--system-prompt', system_prompt),
        ('--tasks', tasks),
    ]
    conv_selected = [name for name, flag in conv_scoped_flags if flag]
    platform_selected = [name for name, flag in [
        ('--version', show_version),
        ('--deployment', deployment),
        ('--env', show_env),
        ('--mcp-status', mcp_status),
        ('--usage-overview', usage_overview),
        ('--trajectory-export', trajectory_export),
    ] if flag]
    discovery_selected = [name for name, flag in [
        ('--list-conversations', list_conversations),
        ('--search-conversations', search_conversations is not None),
    ] if flag]
    # Legacy single-shot modes (each mutually exclusive with everything else).
    legacy_selected = [name for name, flag in [
        ('--list-models', list_models),
        ('--list-projects', list_projects),
    ] if flag]
    if len(conv_selected) > 1:
        raise click.UsageError(
            f"Conflicting conversation-scoped flags: {', '.join(conv_selected)}. "
            f"Pass at most one."
        )
    if len(discovery_selected) > 1:
        raise click.UsageError(
            f"Conflicting discovery flags: {', '.join(discovery_selected)}. "
            f"Pass at most one."
        )
    if legacy_selected and (conv_selected or platform_selected or discovery_selected or len(legacy_selected) > 1):
        other = conv_selected + platform_selected + discovery_selected + legacy_selected
        raise click.UsageError(
            f"Conflicting single-shot flags: {', '.join(other)}. "
            f"Pass at most one."
        )
    # --search-limit is a modifier for --search-conversations; without it,
    # the limit is silently ignored and a positional MESSAGE would be sent as
    # a normal chat message (a mutating LLM request). Reject the orphan.
    if search_limit is not None and search_conversations is None:
        raise click.UsageError(
            "--search-limit requires --search-conversations."
        )
    if search_limit is not None and search_limit < 0:
        raise click.UsageError("--search-limit must be non-negative.")
    # A positional MESSAGE combined with any early-return mode (other than
    # --continue, which consumes it) is silently dropped. Reject.
    if message and not continue_conv and (
        conv_selected or platform_selected or discovery_selected or legacy_selected
    ):
        modes = conv_selected + platform_selected + discovery_selected + legacy_selected
        raise click.UsageError(
            f"Conflicting: MESSAGE cannot be combined with {', '.join(modes)}. "
            f"(Only --continue consumes MESSAGE among these modes.)"
        )
    # --continue sends only the handoff text; the continuation endpoint does
    # not accept images, so --images would be silently discarded (REQ-CLI-003).
    # The same applies to every early-return mode: none of them send images,
    # so --images combined with any mode flag is silently dropped. Only the
    # normal message path (no mode flag) sends images.
    if images and (
        conv_selected or platform_selected or discovery_selected or legacy_selected
    ):
        modes = conv_selected + platform_selected + discovery_selected + legacy_selected
        raise click.UsageError(
            f"--images cannot be combined with {', '.join(modes)} "
            f"(none of these modes send attachments)."
        )
    if conv_selected and platform_selected:
        raise click.UsageError(
            f"Conflicting flags: {', '.join(platform_selected)} cannot be combined "
            f"with {', '.join(conv_selected)}."
        )
    if conv_selected and discovery_selected:
        raise click.UsageError(
            f"Conflicting flags: {', '.join(discovery_selected)} cannot be combined "
            f"with {', '.join(conv_selected)}."
        )
    if discovery_selected and platform_selected:
        raise click.UsageError(
            f"Conflicting flags: {', '.join(discovery_selected)} cannot be combined "
            f"with {', '.join(platform_selected)}."
        )

    answers = None
    if respond_json is not None:
        try:
            answers = json.loads(respond_json)
        except json.JSONDecodeError as e:
            raise click.UsageError(f"--respond-json is not valid JSON: {e}") from e
        if not isinstance(answers, dict):
            raise click.UsageError("--respond-json must be a JSON object {question: answer}.")
        if any(not isinstance(value, str) for value in answers.values()):
            raise click.UsageError("--respond-json answers must be strings.")
    elif respond:
        answers = parse_kv_pairs(respond)
    if answers is not None:
        blank = [key for key, value in answers.items() if not value]
        if blank:
            raise click.UsageError(
                f"Blank answer(s) for: {', '.join(repr(key) for key in blank)}. "
                "Every answer must be a non-empty string."
            )
    if timeout <= 0:
        raise click.UsageError("--timeout must be greater than zero.")
    if not math.isfinite(poll_interval) or poll_interval < 0:
        raise click.UsageError("--poll-interval must be a finite, non-negative number.")
    if cancel_steer is not None and not cancel_steer:
        raise click.UsageError("--cancel-steer requires a non-empty message id.")

    handoff = None
    if continue_conv:
        handoff = message
        if not handoff and not sys.stdin.isatty():
            handoff = sys.stdin.read().strip()
        if not handoff:
            raise click.UsageError("--continue needs a handoff as MESSAGE or piped on stdin.")
    elif not message and not (conv_selected or platform_selected or discovery_selected or legacy_selected):
        raise click.UsageError(
            "Missing argument 'MESSAGE' (required unless using an info flag "
            "like --list-models, --list-conversations, --version, --diff, ...)."
        )

    image_data = [encode_image(path) for path in images]

    resolved_url = _resolve_api_url(api_url)
    client = PhoenixClient(resolved_url, password=password, ca_file=ca_file)
    if client.verify is False:
        click.echo("Warning: TLS certificate and hostname verification disabled by PHOENIX_TLS_INSECURE=1.", err=True)

    # /api/version is auth-exempt (api/auth.rs::is_exempt_path), so --version
    # can run before the auth gate — useful for credential-less connection/
    # build discovery. The other platform/config projections (deployment, env,
    # mcp-status, usage-overview, trajectory-export) are NOT auth-exempt and
    # must run after ensure_authenticated() so they can prompt for a password.
    # If --version is combined with other platform flags, print version then
    # continue to the authenticated projections (don't return early).
    other_platform = deployment or show_env or mcp_status or usage_overview or trajectory_export
    if show_version:
        click.echo("=== VERSION ===")
        _print_json(client.get_version())
        if not other_platform:
            return

    client.ensure_authenticated()

    # Platform & config (REQ-CLI-012) — protected projections. Process every
    # selected flag so `--deployment --env` prints both, not just the first.
    if deployment:
        click.echo("=== DEPLOYMENT ===")
        _print_json(client.get_deployment())
        click.echo("=== DEPLOYMENT RESOURCES ===")
        _print_json(client.get_about_resources())
        click.echo("=== DEPLOYMENT DISK ===")
        _print_json(client.get_deployment_disk())
    if show_env:
        click.echo("=== ENV ===")
        _print_json(client.get_env())
    if mcp_status:
        click.echo("=== MCP STATUS ===")
        _print_json(client.get_mcp_status())
    if usage_overview:
        click.echo("=== USAGE OVERVIEW ===")
        _print_json(client.get_usage_overview())
    if trajectory_export:
        conv = client.get_conversation(conversation)
        click.echo("=== TRAJECTORY EXPORT ===")
        _print_json(client.trajectory_export(conv['id']))
    if deployment or show_env or mcp_status or usage_overview or trajectory_export:
        return

    if list_models:
        data = client.get_models()
        default_model = data.get('default', '')
        for m in data['models']:
            marker = " (default)" if m['id'] == default_model else ""
            plans = format_model_access_plans(m)
            via = f"  via {plans}" if plans else ""
            click.echo(f"  {m['id']:30s} {m.get('provider', ''):10s} {m.get('description', '')}{marker}{via}")
        return

    if list_projects:
        projects = client.get_projects()
        if not projects:
            click.echo("No projects found.")
        else:
            for p in projects:
                convs = p.get('conversation_count', 0)
                click.echo(f"  {p.get('name', p['id']):30s} {convs} conversation(s)  {p.get('repo_root', '')}")
        return

    if list_conversations:
        print_conversations_table(client.list_conversations())
        return

    if search_conversations is not None:
        hits = client.search_conversations(search_conversations, limit=search_limit)
        print_search_hits(hits)
        return

    # Interaction + Introspection (REQ-CLI-009 / 010) -- require -c
    # (validation and conflict checks already done above, before auth.)
    if respond or respond_json is not None or dismiss_question or dismiss_error or cancel_steer is not None:
        conv = client.get_conversation(conversation)
        if answers is not None:
            # Validate keys against the pending questions: the server's
            # answers.get(&q.question) silently drops unknown keys and
            # resumes the model anyway, reporting success. Catch mistyped
            # keys and warn on incomplete answers before sending.
            state = conv.get('state') or {}
            if isinstance(state, dict):
                state_kind = state.get('type') or state.get('kind') or ''
            else:
                state_kind = str(state) if state else ''
            if state_kind == 'awaiting_user_response':
                pending = state.get('questions') or []
                pending_texts = {q.get('question', '') for q in pending if isinstance(q, dict)}
                unknown = [k for k in answers if k not in pending_texts]
                if unknown:
                    raise click.UsageError(
                        f"Unknown question key(s): {', '.join(repr(k) for k in unknown)}. "
                        f"Pending questions: {', '.join(repr(q) for q in sorted(pending_texts))}"
                    )
                unanswered = [q for q in pending_texts if q not in answers]
                if unanswered:
                    raise click.UsageError(
                        f"Incomplete answer map: {len(unanswered)} pending question(s) "
                        f"left unanswered: {', '.join(repr(q) for q in sorted(unanswered))}. "
                        f"The server irreversibly skips unanswered questions."
                    )
            request_id = state.get('request_id') if isinstance(state, dict) else None
            client.respond_to_question(conv['id'], answers, request_id=request_id)
            click.echo(f"Responded to question for {conv.get('slug', conv['id'])}.")
            return
        if dismiss_question:
            state = conv.get('state')
            request_id = state.get('request_id') if isinstance(state, dict) else None
            client.dismiss_question(conv['id'], request_id=request_id)
            click.echo(f"Dismissed question for {conv.get('slug', conv['id'])}.")
            return
        if dismiss_error:
            client.dismiss_error(conv['id'])
            click.echo(f"Dismissed error for {conv.get('slug', conv['id'])}.")
            return
        if cancel_steer is not None:
            client.cancel_steering(conv['id'], cancel_steer)
            click.echo(f"Cancelled steering message {cancel_steer}.")
            return

    if continue_conv:
        conv = client.get_conversation(conversation)
        result = client.continue_conversation(conv['id'], handoff)
        slug = result.get('slug') or result.get('conversation_id')
        status = result.get('status', 'unknown')
        click.echo(f"Continuation: {slug}  [{status}]", err=True)
        if result.get('error'):
            click.echo(f"  error: {result['error']}", err=True)
        # Print the successor id first so automation has the recovery handle
        # even when we exit nonzero (a dispatch_failed continuation still
        # created the successor; the id is the handle to recover it).
        print(result.get('conversation_id', ''))
        if status == 'dispatch_failed':
            sys.exit(1)
        return

    if diff:
        conv = client.get_conversation(conversation)
        print_diff(client.get_diff(conv['id']))
        return
    if git_status:
        conv = client.get_conversation(conversation)
        print_git_status(client.get_git_status(conv['id']))
        return
    if usage:
        conv = client.get_conversation(conversation)
        _print_json(client.get_usage(conv['id']))
        return
    if system_prompt:
        conv = client.get_conversation(conversation)
        _print_json(client.get_system_prompt(conv['id']))
        return
    if tasks:
        conv = client.get_conversation(conversation)
        print_tasks(client.get_tasks(conv['id']).get('tasks', []))
        return
    if conversation:
        conv = client.get_conversation(conversation)
        mode_label = conv.get('conv_mode_label', '')
        mode_suffix = f" ({mode_label})" if mode_label else ""
        click.echo(f"Continuing conversation: {conv.get('slug', conv['id'])}{mode_suffix}", err=True)
        click.echo("Sending message...", err=True)
        client.send_message(conv['id'], message, image_data)
    else:
        cwd = directory or os.getcwd()
        click.echo("Sending message...", err=True)
        conv = client.create_conversation(cwd, message, image_data, model=model, access_plan=access_plan)
        mode_label = conv.get('conv_mode_label', '')
        mode_suffix = f" ({mode_label})" if mode_label else ""
        click.echo(f"Created conversation: {conv.get('slug', conv['id'])}{mode_suffix}", err=True)

    if poll:
        click.echo("Waiting for response (polling)...", err=True)
    else:
        click.echo("Streaming response...", err=True)

    result = client.wait_for_response(conv['id'], timeout, poll_interval, poll)

    print(format_response(result))


_MAX_ERROR_BODY_BYTES = 16 * 1024
_MAX_ERROR_MESSAGE_CHARS = 1024
_ERROR_BODY_DEADLINE_SECONDS = 1.0
_ERROR_READ_TIMEOUT_SECONDS = 0.5


def _reject_json_constant(_value: str) -> None:
    raise ValueError('Invalid JSON constant')


def _safe_error_message(body: bytes) -> str | None:
    try:
        envelope = json.loads(body.decode('utf-8'), parse_constant=_reject_json_constant)
        if not isinstance(envelope, dict):
            return None
        message = envelope.get('error')
        if not isinstance(message, str):
            return None
        message = ''.join(char if char.isprintable() else ' ' for char in message).strip()
        if not message:
            return None
        if len(message) > _MAX_ERROR_MESSAGE_CHARS:
            message = message[:_MAX_ERROR_MESSAGE_CHARS] + '…'
        return message
    except (UnicodeError, ValueError, RecursionError):
        return None


def _report_http_error(status: int, message: str | None = None) -> None:
    suffix = f' - {message}' if message else ''
    click.echo(f'API error: HTTP {status}{suffix}', err=True)


def _is_tls_verification_error(error: BaseException) -> bool:
    pending = [error]
    seen = set()
    while pending:
        current = pending.pop()
        if id(current) in seen:
            continue
        seen.add(id(current))
        message = str(current).upper()
        if (isinstance(current, ssl.SSLCertVerificationError)
                or 'CERTIFICATE_VERIFY_FAILED' in message
                or 'CERTIFICATE VERIFY FAILED' in message):
            return True
        pending.extend(cause for cause in (current.__cause__, current.__context__) if cause is not None)
    return False


def main_with_error_handling():
    try:
        main(standalone_mode=False)
    except click.ClickException as e:
        # standalone_mode=False makes Click raise UsageError/ClickException
        # instead of handling them; surface them cleanly instead of a traceback.
        e.show()
        sys.exit(e.exit_code)
    except click.Abort:
        click.echo("Aborted", err=True)
        sys.exit(1)
    except PhoenixError as e:
        click.echo(f"Error: {e}", err=True)
        sys.exit(1)
    except httpx.HTTPStatusError as e:
        if isinstance(e, _BufferedHTTPStatusError):
            message = e.safe_message
        else:
            message = None
        _report_http_error(e.response.status_code, message)
        sys.exit(1)
    except httpx.ConnectError as e:
        if _is_tls_verification_error(e):
            click.echo(
                "Error: TLS verification failed. "
                "Check the server hostname and certificate; select its CA with --ca-cert FILE "
                "or PHOENIX_TLS_CA_FILE. Verification is never retried insecurely.",
                err=True,
            )
        else:
            click.echo("Error: cannot connect to Phoenix server. Is it running? (./dev.py up)", err=True)
        sys.exit(1)
    except (httpx.ReadTimeout, httpx.ConnectTimeout):
        click.echo("Error: connection timed out", err=True)
        sys.exit(1)
    except SSEError:
        click.echo("Error: server did not return an event stream.", err=True)
        sys.exit(1)
    except httpx.HTTPError:
        click.echo("HTTP error: request failed", err=True)
        sys.exit(1)
    except KeyboardInterrupt:
        click.echo("\nInterrupted", err=True)
        sys.exit(130)


if __name__ == '__main__':
    main_with_error_handling()
