#!/usr/bin/env python3
"""Real HTTP/1.1 mock Anthropic SSE + Streamable HTTP MCP server for Patina 2-machine runs."""
import http.server
import json
import os
import socketserver
import sys
import threading
import time

PORT = int(os.environ.get("PHOENIX_PROVIDER_PORT", "9000"))
SESSION_ID = "patina-mcp-sess-1"
STATS_LOCK = threading.Lock()
STATS = {"stall_sse_started": 0, "stall_mcp_started": 0}


def bump_stat(key):
    with STATS_LOCK:
        STATS[key] += 1


def get_stats():
    with STATS_LOCK:
        return dict(STATS)


class ThreadingHTTPServer(socketserver.ThreadingMixIn, http.server.HTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def sse_event(name, data_obj):
    return f"event: {name}\ndata: {json.dumps(data_obj, ensure_ascii=False)}\n\n".encode("utf-8")


def extract_prompt_info(body):
    msgs = body.get("messages", [])
    has_tool_result = False
    last_user_text = ""
    last_tool_result_text = ""
    # Only treat the current turn as post-tool if the LAST message carries a tool_result.
    if msgs:
        last_content = msgs[-1].get("content")
        if isinstance(last_content, list):
            for block in last_content:
                if isinstance(block, dict) and block.get("type") == "tool_result":
                    has_tool_result = True
                    c = block.get("content", "")
                    if isinstance(c, str):
                        last_tool_result_text = c
                    elif isinstance(c, list):
                        last_tool_result_text = " ".join(
                            x.get("text", "") for x in c if isinstance(x, dict)
                        )
    for m in msgs:
        role = m.get("role")
        content = m.get("content")
        if isinstance(content, str) and role == "user":
            last_user_text = content
        elif isinstance(content, list) and role == "user":
            for block in content:
                if isinstance(block, dict) and block.get("type") == "text":
                    last_user_text = block.get("text", last_user_text)
    return last_user_text, has_tool_result, last_tool_result_text


class ProviderHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def _read_json(self):
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length > 0 else b""
        return json.loads(raw.decode("utf-8")) if raw else {}

    def _send_sse_headers(self):
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream; charset=utf-8")
        self.send_header("Cache-Control", "no-cache")
        self.send_header("Connection", "close")
        self.end_headers()

    def _write_sse(self, name, obj):
        self.wfile.write(sse_event(name, obj))
        self.wfile.flush()

    def _stream_text_reply(self, msg_id, chunks):
        self._send_sse_headers()
        self._write_sse(
            "message_start",
            {
                "type": "message_start",
                "message": {
                    "id": msg_id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": "claude-sonnet-5-5",
                    "stop_reason": None,
                    "stop_sequence": None,
                    "usage": {"input_tokens": 12, "output_tokens": 1},
                },
            },
        )
        self._write_sse(
            "content_block_start",
            {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
        )
        for ch in chunks:
            self._write_sse(
                "content_block_delta",
                {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": ch}},
            )
            time.sleep(0.01)
        self._write_sse("content_block_stop", {"type": "content_block_stop", "index": 0})
        self._write_sse(
            "message_delta",
            {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": None}, "usage": {"output_tokens": 18}},
        )
        self._write_sse("message_stop", {"type": "message_stop"})

    def _stream_tool_use(self, msg_id, tool_id, tool_name, json_fragments):
        self._send_sse_headers()
        self._write_sse(
            "message_start",
            {
                "type": "message_start",
                "message": {
                    "id": msg_id,
                    "type": "message",
                    "role": "assistant",
                    "content": [],
                    "model": "claude-sonnet-5-5",
                    "stop_reason": None,
                    "stop_sequence": None,
                    "usage": {"input_tokens": 15, "output_tokens": 1},
                },
            },
        )
        self._write_sse(
            "content_block_start",
            {
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "tool_use", "id": tool_id, "name": tool_name, "input": {}},
            },
        )
        for frag in json_fragments:
            self._write_sse(
                "content_block_delta",
                {"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": frag}},
            )
            time.sleep(0.01)
        self._write_sse("content_block_stop", {"type": "content_block_stop", "index": 0})
        self._write_sse(
            "message_delta",
            {"type": "message_delta", "delta": {"stop_reason": "tool_use", "stop_sequence": None}, "usage": {"output_tokens": 22}},
        )
        self._write_sse("message_stop", {"type": "message_stop"})

    def _handle_anthropic(self):
        body = self._read_json()
        prompt, has_tool_result, tool_result_text = extract_prompt_info(body)
        if "STALL_MID_STREAM" in prompt and not has_tool_result:
            self._send_sse_headers()
            self._write_sse(
                "message_start",
                {
                    "type": "message_start",
                    "message": {
                        "id": "msg_stall",
                        "type": "message",
                        "role": "assistant",
                        "content": [],
                        "model": "claude-sonnet-5-5",
                        "stop_reason": None,
                        "stop_sequence": None,
                        "usage": {"input_tokens": 10, "output_tokens": 1},
                    },
                },
            )
            self._write_sse(
                "content_block_start",
                {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}},
            )
            self._write_sse(
                "content_block_delta",
                {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "partial-before-stall"}},
            )
            bump_stat("stall_sse_started")
            # Hold TCP socket open for 15 minutes (virtual time -> ~50ms wall under Patina!)
            time.sleep(900)
            return

        if "MCP_TOOL" in prompt and not has_tool_result:
            self._stream_tool_use(
                "msg_mcp_call",
                "toolu_mcp_1",
                "remote__echo",
                ['{"msg":', '"hello-mcp-🦀日本語"}'],
            )
            return

        if "MCP_STALL" in prompt and not has_tool_result:
            self._stream_tool_use(
                "msg_mcp_stall",
                "toolu_mcp_stall",
                "remote__stall_tool",
                ['{"seconds":', '900}'],
            )
            return

        if has_tool_result:
            self._stream_text_reply(
                "msg_after_tool",
                ["TOOL_DONE:", tool_result_text[:120]],
            )
            return

        # Default TEXT_OK with multi-byte UTF-8 emojis & CJK split across deltas
        self._stream_text_reply(
            "msg_text_ok",
            ["HELLO_SSE_", "🦀🔥", "日本語_", "COMPLETE"],
        )

    def _send_json(self, code, obj, extra_headers=None):
        raw = json.dumps(obj, ensure_ascii=False).encode("utf-8")
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(raw)))
        if extra_headers:
            for k, v in extra_headers.items():
                self.send_header(k, v)
        self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(raw)
        self.wfile.flush()

    def _handle_mcp(self):
        body = self._read_json()
        method = body.get("method")
        req_id = body.get("id")
        if method == "initialize":
            self._send_json(
                200,
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": {"tools": {}},
                        "serverInfo": {"name": "patina-mock-mcp", "version": "1.0.0"},
                    },
                },
                extra_headers={"mcp-session-id": SESSION_ID},
            )
            return
        if method == "notifications/initialized" or req_id is None:
            self.send_response(202)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
            return
        if method == "tools/list":
            self._send_json(
                200,
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "tools": [
                            {
                                "name": "echo",
                                "description": "Echo message over HTTP MCP",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {"msg": {"type": "string"}},
                                    "required": ["msg"],
                                },
                            },
                            {
                                "name": "stall_tool",
                                "description": "Stall open HTTP socket for timeout/Stop testing",
                                "inputSchema": {
                                    "type": "object",
                                    "properties": {"seconds": {"type": "integer"}},
                                },
                            },
                        ]
                    },
                },
            )
            return
        if method == "tools/call":
            params = body.get("params", {})
            tname = params.get("name")
            args = params.get("arguments", {})
            if tname == "stall_tool":
                bump_stat("stall_mcp_started")
                time.sleep(900)
                return
            msg = args.get("msg", "")
            self._send_json(
                200,
                {
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{"type": "text", "text": f"mcp-echo:{msg}"}],
                        "isError": False,
                    },
                },
            )
            return
        self._send_json(
            200,
            {"jsonrpc": "2.0", "id": req_id, "error": {"code": -32601, "message": f"unknown method {method}"}},
        )

    def do_POST(self):
        try:
            if self.path.startswith("/v1/messages"):
                self._handle_anthropic()
            elif self.path.startswith("/mcp"):
                self._handle_mcp()
            else:
                self._send_json(404, {"error": "not found"})
        except (BrokenPipeError, ConnectionResetError):
            pass

    def do_GET(self):
        if self.path == "/health":
            self._send_json(200, {"ok": True})
        elif self.path == "/stats":
            self._send_json(200, get_stats())
        elif self.path.startswith("/mcp"):
            # Streamable HTTP optional GET SSE channel: return 405 Method Not Allowed per MCP spec
            self.send_response(405)
            self.send_header("Content-Length", "0")
            self.send_header("Connection", "close")
            self.end_headers()
        else:
            self._send_json(404, {"error": "not found"})

    def do_DELETE(self):
        self.send_response(200)
        self.send_header("Content-Length", "0")
        self.send_header("Connection", "close")
        self.end_headers()


if __name__ == "__main__":
    srv = ThreadingHTTPServer(("0.0.0.0", PORT), ProviderHandler)
    srv.serve_forever()
