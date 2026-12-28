import contextlib
import importlib.util
import io
import json
import os
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from unittest.mock import Mock, patch

from click.testing import CliRunner


SPEC = importlib.util.spec_from_file_location(
    "phoenix_client", Path(__file__).parents[1] / "phoenix-client.py"
)
phoenix_client = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(phoenix_client)


def setUpModule():
    global client_env
    client_env = patch.dict(os.environ, {
        "PHOENIX_TLS_INSECURE": "", "PHOENIX_TLS_CA_FILE": "",
        "PHOENIX_PASSWORD": "", "PHOENIX_API_URL": "",
        "SSL_CERT_FILE": "", "SSL_CERT_DIR": "",
    })
    client_env.start()


def tearDownModule():
    client_env.stop()


class _PhoenixServer(ThreadingHTTPServer):
    def handle_error(self, request, client_address):
        if not isinstance(sys.exc_info()[1], (ConnectionResetError, ssl.SSLEOFError)):
            super().handle_error(request, client_address)


class _PhoenixHandler(BaseHTTPRequestHandler):
    default_request_version = 'HTTP/1.0'

    def do_GET(self):
        self.server.requests.append((self.path, self.headers.get("Authorization")))
        if self.path == "/api/auth/status":
            body = json.dumps({
                "auth_required": self.server.auth_required,
                "authenticated": self.headers.get("Authorization") == "Bearer test-password",
            }).encode()
            content_type = "application/json"
        elif self.path == "/api/version":
            if self.server.redirect:
                self.send_response(302)
                self.send_header("Location", self.server.redirect)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            body = b'{"version":"test"}'
            content_type = "application/json"
        elif self.path == "/api/conversations/c/stream":
            body = (b'event: init\ndata: {"conversation":{"state":"awaiting_user_response"},'
                    b'"messages":[]}\n\n')
            content_type = "text/event-stream"
        else:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Type", content_type)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_CONNECT(self):
        self.server.requests.append((self.path, self.headers.get('Authorization')))
        self.send_error(502)

    def log_message(self, format, *args):
        pass


class PhoenixClientEndpointSafetyTests(unittest.TestCase):
    def run_cli(self, args):
        stdout, stderr = io.StringIO(), io.StringIO()
        with patch.object(sys, 'argv', ['phoenix-client.py', *args]), \
             contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
            with self.assertRaises(SystemExit) as exited:
                phoenix_client.main_with_error_handling()
        self.assertEqual(exited.exception.code, 1)
        return stdout.getvalue() + stderr.getvalue()

    def test_original_authority_port_validation_precedes_client_creation(self):
        authorities = (
            'localhost:', 'localhost:0', 'localhost:00000', 'localhost:-1',
            'localhost:+1', 'localhost:65536', 'localhost:99999999999999999999',
            'localhost:abc', 'localhost:1x', 'localhost:1:2', 'localhost:' + '0' * 5000 + '1',
            '[::1]:', '[::1]:0', '[::1]:-1', '[::1]:65536', '[::1]:abc',
            '[::1]:12:34', '[::1]trailing:80',
        )
        for authority in authorities:
            url = f'https://{authority}/base'
            with self.subTest(url=url), patch.object(phoenix_client.httpx, 'Client') as http_client, \
                 patch('socket.socket') as socket_type:
                with self.assertRaises(phoenix_client.PhoenixError):
                    phoenix_client.PhoenixClient(url)
                http_client.assert_not_called()
                socket_type.assert_not_called()
        with patch.object(phoenix_client, '_tls_verify', return_value=True), \
             patch.object(phoenix_client.httpx, 'Client'):
            for authority in ('localhost', 'localhost:1', 'localhost:00080', 'localhost:65535',
                              '[::1]', '[::1]:1', '[::1]:00443', '[::1]:65535'):
                with self.subTest(valid=authority):
                    phoenix_client.PhoenixClient(f'https://{authority}')

    def test_invalid_header_password_rejected_before_http_client_or_output(self):
        for suffix in ('\r\nX-Injected: yes', '\n', '\x00', '\x01', '\x7f', ' ', '\t', 'é'):
            secret = 'never-print-this-secret' + suffix
            with self.subTest(suffix=repr(suffix)), \
                 patch.object(phoenix_client.httpx, 'Client') as http_client:
                output = self.run_cli(['--api-url', 'https://example.test', '--version', '--password', secret])
                self.assertIn('Password contains characters', output)
                self.assertNotIn('never-print-this-secret', output)
                self.assertNotIn('X-Injected', output)
                http_client.assert_not_called()

    def test_valid_header_passwords_are_not_unnecessarily_restricted(self):
        for password in ('p@ss!word/=+._-~', 'internal space', 'internal\ttab', ' leading'):
            with self.subTest(password=password), patch.object(phoenix_client, '_tls_verify', return_value=True):
                client = phoenix_client.PhoenixClient('https://example.test', password=password)
                self.addCleanup(client.http.close)
                self.assertEqual(client.http.headers['Authorization'], f'Bearer {password}')

    def test_prompted_invalid_header_password_rejected_before_retry(self):
        client = phoenix_client.PhoenixClient('https://example.test')
        self.addCleanup(client.http.close)
        with patch.object(client, 'check_auth', return_value={'auth_required': True, 'authenticated': False}), \
             patch('getpass.getpass', return_value='never-print-this-secret\r\nX-Injected: yes'), \
             patch.object(phoenix_client.httpx, 'Client') as http_client:
            with self.assertRaises(phoenix_client.PhoenixError) as raised:
                client.ensure_authenticated()
            self.assertNotIn('never-print-this-secret', str(raised.exception))
            http_client.assert_not_called()

    def test_http_failures_never_report_transport_or_response_credentials(self):
        secret = 'transport-echo-secret'
        httpx = phoenix_client.httpx
        errors = ((httpx.ConnectError, True), (httpx.ConnectError, False),
                  (httpx.ReadTimeout, False), (httpx.ConnectTimeout, False),
                  (httpx.WriteError, False), (httpx.LocalProtocolError, False), (None, False))
        for error_type, tls_error in errors:
            seen = []
            def handler(request):
                authorization = request.headers['Authorization']
                seen.append(authorization)
                if error_type:
                    reason = 'CERTIFICATE_VERIFY_FAILED: ' if tls_error else 'connection error: '
                    raise error_type(f'{reason}{authorization}', request=request)
                return httpx.Response(401, text=f'credential in response: {authorization}')
            transport = httpx.MockTransport(handler)
            def new_client(client, timeout):
                return httpx.Client(transport=transport, headers=client._auth_headers(),
                                    follow_redirects=False, trust_env=False)
            with self.subTest(error=error_type, tls_error=tls_error), \
                 patch.object(phoenix_client.PhoenixClient, '_new_http_client', new_client):
                output = self.run_cli(['--api-url', 'https://example.test', '--version', '--password', secret])
                self.assertEqual(seen, [f'Bearer {secret}'])
                self.assertNotIn(secret, output)
                self.assertNotIn('Bearer', output)
                self.assertNotIn('Traceback', output)
                if error_type is None:
                    self.assertIn('HTTP 401', output)

    def run_interaction_conflict(self, body, content_type='application/json', secret='conflict-secret', status=409):
        httpx = phoenix_client.httpx
        calls = []

        def handler(request):
            calls.append((request.method, request.url.path))
            if request.url.path == '/api/auth/status':
                return httpx.Response(200, json={'auth_required': True, 'authenticated': True})
            if request.url.path == '/api/conversations/by-slug/c':
                return httpx.Response(200, json={'conversation': {'id': 'c', 'slug': 'c'}})
            return httpx.Response(status, headers={'content-type': content_type}, content=body)

        transport = httpx.MockTransport(handler)
        def new_client(client, timeout):
            return httpx.Client(transport=transport, headers=client._auth_headers(), follow_redirects=False)

        with patch.object(phoenix_client.PhoenixClient, '_new_http_client', new_client):
            output = self.run_cli(['--api-url', 'https://example.test', '--password', secret,
                                   '-c', 'c', '--continue', 'handoff'])
        self.assertEqual(calls, [('GET', '/api/auth/status'), ('GET', '/api/conversations/by-slug/c'),
                                 ('POST', '/api/conversations/c/continue')])
        self.assertNotIn('Traceback', output)
        return output

    def test_interaction_conflict_shows_phoenix_error(self):
        body = json.dumps({'error': 'Conversation is not context-exhausted',
                           'error_type': 'not_context_exhausted', 'continuation_id': 'c2'}).encode()
        output = self.run_interaction_conflict(body)
        self.assertIn('API error: HTTP 409 - Conversation is not context-exhausted', output)
        self.assertNotIn('conflict-secret', output)
        self.assertNotIn('not_context_exhausted', output)

    def test_conflict_redacts_bearer_password_after_json_decoding(self):
        for secret in ('conflict-secret', 'se"c\\ret', ' leading\tsecret'):
            encoded_secret = ''.join(f'\\u{ord(char):04x}' for char in secret)
            direct = json.dumps({'error': f'Conflict for Bearer {secret}; password {secret}',
                                 'error_type': 'conflict'}).encode()
            escaped = ('{"error":"Conflict for Bearer ' + encoded_secret
                       + '; password ' + encoded_secret + '","error_type":"conflict"}').encode()
            for body in (direct, escaped):
                with self.subTest(secret=repr(secret), escaped=body == escaped):
                    output = self.run_interaction_conflict(body, secret=secret)
                    self.assertIn('API error: HTTP 409 - Conflict for Bearer [redacted]; password [redacted]', output)
                    self.assertNotIn(secret, output)
                    self.assertNotIn(encoded_secret, output)

    def test_invalid_or_unsafe_conflicts_fall_back_to_status(self):
        invalid = (
            (b'not json conflict-secret', 'application/json'),
            (b'{"error":"conflict-secret"}', 'application/json'),
            (b'{"error":"conflict-secret","error_type":null}', 'application/json'),
            (b'{"error":" ","error_type":"conflict"}', 'application/json'),
            (b'{"error":["conflict-secret"],"error_type":"conflict"}', 'application/json'),
            (b'["conflict-secret"]', 'application/json'),
            (b'{"error":"conflict-secret","error_type":"conflict"}', 'text/plain'),
            (b'{"error":"conflict-secret","error_type":"conflict"}' + b' ' * 17000, 'application/json'),
            (b'{"error":"\xff","error_type":"conflict"}', 'application/json'),
            (b'[' * 2000 + b']' * 2000, 'application/json'),
        )
        for body, content_type in invalid:
            with self.subTest(body_length=len(body), content_type=content_type):
                output = self.run_interaction_conflict(body, content_type)
                self.assertEqual(output.strip(), 'API error: HTTP 409')
                self.assertNotIn('conflict-secret', output)
        body = json.dumps({'error': 'conflict-secret', 'error_type': 'conflict'}).encode()
        self.assertEqual(self.run_interaction_conflict(body, status=500).strip(), 'API error: HTTP 500')

    def test_conflict_falls_back_if_sanitization_or_redaction_recreates_secret(self):
        for secret, message in (('redacted', 'redacted'), ('a b', 'a\nb')):
            with self.subTest(secret=secret):
                body = json.dumps({'error': message, 'error_type': 'conflict'}).encode()
                output = self.run_interaction_conflict(body, secret=secret)
                self.assertEqual(output.strip(), 'API error: HTTP 409')
                self.assertNotIn(secret, output)

    def test_conflict_requires_safe_request_authorization(self):
        httpx = phoenix_client.httpx
        body = {'error': 'Server conflict', 'error_type': 'conflict'}
        missing_request = httpx.Response(409, json=body)
        self.assertIsNone(phoenix_client._safe_conflict_message(missing_request))
        for header, expected in ((None, 'Server conflict'), ('Basic password', None),
                                 ('Bearer ', None), ('bEaReR password', 'Server conflict')):
            with self.subTest(header=header):
                headers = {} if header is None else {'Authorization': header}
                request = httpx.Request('GET', 'https://example.test', headers=headers)
                response = httpx.Response(409, json=body, request=request)
                self.assertEqual(phoenix_client._safe_conflict_message(response), expected)

    def test_conflict_message_does_not_read_an_unbuffered_response(self):
        httpx = phoenix_client.httpx

        class Unreadable(httpx.SyncByteStream):
            def __iter__(self):
                raise AssertionError('conflict body must not be read')

        response = httpx.Response(
            409, request=httpx.Request('POST', 'https://example.test'),
            headers={'content-type': 'application/json', 'content-length': '10'}, stream=Unreadable(),
        )
        self.assertIsNone(phoenix_client._safe_conflict_message(response))

    def test_conflict_message_is_sanitized_bounded_and_redacted_before_truncation(self):
        message = ('A' * 1015 + 'conflict-secret' + '\x1b[31m\n' + 'X' * 2000)
        body = json.dumps({'error': message, 'error_type': 'conflict'}).encode()
        output = self.run_interaction_conflict(body)
        shown = output.removeprefix('API error: HTTP 409 - ').rstrip('\n')
        self.assertLessEqual(len(shown), phoenix_client._MAX_CONFLICT_MESSAGE_CHARS + 1)
        self.assertTrue(shown.endswith('…'))
        self.assertNotIn('conflict-secret', output)
        self.assertNotIn('conflict-', output)
        body = json.dumps({'error': 'bad\x1b[31m\nnext\x00line', 'error_type': 'conflict'}).encode()
        output = self.run_interaction_conflict(body)
        self.assertEqual(output.strip(), 'API error: HTTP 409 - bad [31m next line')

    def test_sse_http_errors_do_not_read_slow_trickle_bodies(self):
        httpx = phoenix_client.httpx
        secret = 'sse-secret'
        body = json.dumps({'error': f'Busy: {secret}', 'error_type': 'agent_busy'}).encode()

        class SlowTrickle(httpx.SyncByteStream):
            def __init__(self):
                self.reads = 0
                self.closed = False

            def __iter__(self):
                for byte in body:
                    self.reads += 1
                    time.sleep(0.025)  # Each byte arrives within the 1s overall timeout.
                    yield bytes([byte])

            def close(self):
                self.closed = True

        for status in (409, 302, 401):
            stream, calls = SlowTrickle(), []

            def handler(request):
                calls.append((request.method, request.url.path))
                if request.url.path == '/api/auth/status':
                    return httpx.Response(200, json={'auth_required': True, 'authenticated': True})
                if request.url.path == '/api/conversations/by-slug/c':
                    return httpx.Response(200, json={'conversation': {'id': 'c', 'slug': 'c'}})
                if request.url.path == '/api/conversations/c/chat':
                    return httpx.Response(200)
                self.assertEqual(request.url.path, '/api/conversations/c/stream')
                headers = {'content-type': 'application/json', 'content-length': str(len(body))}
                return httpx.Response(status, headers=headers, stream=stream)

            transport = httpx.MockTransport(handler)
            def new_client(client, timeout):
                return httpx.Client(transport=transport, headers=client._auth_headers(), follow_redirects=False)

            with self.subTest(status=status), patch.object(phoenix_client.PhoenixClient, '_new_http_client', new_client):
                start = time.monotonic()
                output = self.run_cli(['--api-url', 'https://example.test', '--password', secret,
                                       '-c', 'c', '--timeout', '1', 'hello'])
                self.assertLess(time.monotonic() - start, 1.0)
                self.assertEqual(stream.reads, 0)
                self.assertTrue(stream.closed)
                self.assertEqual(calls, [('GET', '/api/auth/status'), ('GET', '/api/conversations/by-slug/c'),
                                         ('POST', '/api/conversations/c/chat'), ('GET', '/api/conversations/c/stream')])
                self.assertTrue(output.strip().endswith(f'API error: HTTP {status}'), output)
                self.assertNotIn(secret, output)
                self.assertNotIn('Traceback', output)

    def test_sse_conflict_from_slow_trickle_server_returns_promptly(self):
        body = b'{"error":"server is busy","error_type":"agent_busy"}'
        stop = threading.Event()

        class SlowServer(BaseHTTPRequestHandler):
            def do_GET(self):
                self.send_response(409)
                self.send_header('Content-Type', 'application/json')
                self.send_header('Content-Length', str(len(body)))
                self.end_headers()
                for byte in body:
                    if stop.wait(0.05):
                        return
                    try:
                        self.wfile.write(bytes([byte]))
                        self.wfile.flush()
                    except (BrokenPipeError, ConnectionResetError):
                        return

            def log_message(self, format, *args):
                pass

        server = ThreadingHTTPServer(('127.0.0.1', 0), SlowServer)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join, 2)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        self.addCleanup(stop.set)
        client = phoenix_client.PhoenixClient(f'http://127.0.0.1:{server.server_port}')
        self.addCleanup(client.http.close)
        with patch.object(phoenix_client, 'main', side_effect=lambda **kwargs: client.stream_until_complete('c', 1)):
            start = time.monotonic()
            output = self.run_cli([])
            self.assertLess(time.monotonic() - start, 1.0)
            self.assertEqual(output.strip(), 'API error: HTTP 409')

    def test_sse_buffered_conflict_reports_status_only(self):
        httpx = phoenix_client.httpx
        client = phoenix_client.PhoenixClient('https://example.test', password='sse-secret')
        self.addCleanup(client.http.close)
        transport = httpx.MockTransport(lambda request: httpx.Response(
            409, json={'error': 'Busy: sse-secret', 'error_type': 'agent_busy'}))
        with patch.object(client, '_new_http_client', side_effect=lambda timeout: httpx.Client(
                 transport=transport, headers=client._auth_headers())), \
             patch.object(phoenix_client, 'main', side_effect=lambda **kwargs: client.stream_until_complete('c', 1)):
            self.assertEqual(self.run_cli([]).strip(), 'API error: HTTP 409')

    def test_sse_requires_successful_status_and_reports_non_sse(self):
        httpx = phoenix_client.httpx
        client = phoenix_client.PhoenixClient('https://example.test', password='sse-secret')
        self.addCleanup(client.http.close)
        valid_event = 'event: init\ndata: {"conversation":{"state":"awaiting_user_response"},"messages":[]}\n\n'
        for status, content_type in ((302, 'text/event-stream'), (401, 'text/event-stream'),
                                     (500, 'text/plain'), (200, 'badtype-sse-secret')):
            seen = []
            def handler(request):
                seen.append(request.headers['Authorization'])
                return httpx.Response(status, headers={'content-type': content_type}, text=valid_event)
            transport = httpx.MockTransport(handler)
            def new_client(timeout):
                return httpx.Client(transport=transport, headers=client._auth_headers(), follow_redirects=False)
            with self.subTest(status=status, content_type=content_type), \
                 patch.object(client, '_new_http_client', new_client), \
                 patch.object(phoenix_client, 'main', side_effect=lambda **kwargs: client.stream_until_complete('c', 1)):
                output = self.run_cli([])
                self.assertEqual(seen, ['Bearer sse-secret'])
                self.assertNotIn('sse-secret', output)
                self.assertNotIn('Traceback', output)
                self.assertIn(f'HTTP {status}' if status != 200 else 'did not return an event stream', output)
        transport = httpx.MockTransport(lambda request: httpx.Response(
            200, headers={'content-type': 'text/event-stream'}, text=valid_event))
        with patch.object(client, '_new_http_client', side_effect=lambda timeout: httpx.Client(transport=transport)):
            result = client.stream_until_complete('c', 1)
        self.assertEqual(result['conversation']['state'], 'awaiting_user_response')


class PhoenixClientTlsTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        if not shutil.which("openssl"):
            raise unittest.SkipTest("openssl is needed for disposable TLS certificates")
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.root = Path(cls.temp.name)

        def openssl(*args):
            subprocess.run(["openssl", *map(str, args)], check=True,
                           stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)

        ca_config = cls.root / "ca.cnf"
        ca_config.write_text("""[req]
        distinguished_name = dn
        x509_extensions = ca
        prompt = no
        [dn]
        CN = disposable Phoenix test CA
        [ca]
        basicConstraints = critical,CA:TRUE
        keyUsage = critical,keyCertSign,cRLSign
        subjectKeyIdentifier = hash
        authorityKeyIdentifier = keyid:always
        nameConstraints = critical,permitted;DNS:localhost,permitted;DNS:.local,permitted;IP:127.0.0.0/255.0.0.0,permitted;IP:::1/ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff
        """)
        cls.ca = cls.root / "ca.pem"
        ca_key = cls.root / "ca.key"
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                "-config", ca_config, "-keyout", ca_key, "-out", cls.ca)

        ipv4_ca_config = cls.root / 'ipv4-ca.cnf'
        ipv4_ca_config.write_text(ca_config.read_text().replace(
            ',permitted;IP:::1/ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff', ''))
        cls.ipv4_ca = cls.root / 'ipv4-ca.pem'
        ipv4_ca_key = cls.root / 'ipv4-ca.key'
        openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '2',
                '-config', ipv4_ca_config, '-keyout', ipv4_ca_key, '-out', cls.ipv4_ca)

        def certificate(name, sans, ca=cls.ca, signing_key=ca_key):
            config = cls.root / f"{name}.cnf"
            config.write_text(f"""[req]
            distinguished_name = dn
            prompt = no
            [dn]
            CN = localhost
            [server]
            basicConstraints = critical,CA:FALSE
            keyUsage = critical,digitalSignature,keyEncipherment
            subjectKeyIdentifier = hash
            authorityKeyIdentifier = keyid,issuer
            extendedKeyUsage = serverAuth
            subjectAltName = {sans}
            """)
            key, csr, cert = (cls.root / f"{name}.{ext}" for ext in ("key", "csr", "pem"))
            openssl("req", "-new", "-newkey", "rsa:2048", "-nodes", "-config", config,
                    "-keyout", key, "-out", csr)
            openssl("x509", "-req", "-in", csr, "-CA", ca, "-CAkey", signing_key,
                    "-CAcreateserial", "-days", "2", "-extfile", config,
                    "-extensions", "server", "-out", cert)
            return cert, key

        def server(cert_and_key=None):
            httpd = _PhoenixServer(("127.0.0.1", 0), _PhoenixHandler)
            httpd.requests = []
            httpd.auth_required = True
            httpd.redirect = None
            if cert_and_key:
                context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
                context.load_cert_chain(*map(str, cert_and_key))
                httpd.socket = context.wrap_socket(httpd.socket, server_side=True)
            thread = threading.Thread(target=httpd.serve_forever, daemon=True)
            thread.start()
            cls.addClassCleanup(thread.join)
            cls.addClassCleanup(httpd.server_close)
            cls.addClassCleanup(httpd.shutdown)
            return httpd

        cls.https = server(certificate("valid", "DNS:localhost,DNS:phoenix.local"))
        cls.ip = server(certificate("ip", "IP:127.0.0.1"))
        cls.mixed_cert = certificate('mixed', 'DNS:localhost,IP:127.0.0.1,IP:::1')
        cls.mixed = server(cls.mixed_cert)
        cls.mixed_forbidden = server(certificate('mixed-forbidden', 'DNS:localhost,IP:127.0.0.1,IP:::1',
                                                cls.ipv4_ca, ipv4_ca_key))
        cls.constrained = server(certificate("outside", "DNS:localhost,DNS:outside.example"))
        self_signed_key = cls.root / "self-signed.key"
        cls.self_signed_cert = cls.root / "self-signed.pem"
        openssl("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
                "-config", cls.root / "valid.cnf", "-extensions", "server",
                "-keyout", self_signed_key, "-out", cls.self_signed_cert)
        cls.self_signed = server((cls.self_signed_cert, self_signed_key))
        cls.http = server()

        def intermediate(name, constraints):
            config = cls.root / f'{name}.cnf'
            config.write_text(f'''[req]
            distinguished_name = dn
            prompt = no
            [dn]
            CN = {name}
            [ca]
            basicConstraints = {constraints}CA:TRUE
            keyUsage = critical,keyCertSign,cRLSign
            subjectKeyIdentifier = hash
            authorityKeyIdentifier = keyid,issuer
            ''')
            key, csr, cert = (cls.root / f'{name}.{ext}' for ext in ('key', 'csr', 'pem'))
            openssl('req', '-new', '-newkey', 'rsa:2048', '-nodes', '-config', config,
                    '-keyout', key, '-out', csr)
            openssl('x509', '-req', '-in', csr, '-CA', cls.ca, '-CAkey', ca_key,
                    '-CAcreateserial', '-days', '2', '-extfile', config,
                    '-extensions', 'ca', '-out', cert)
            leaf_csr, leaf_key, leaf_cert = (cls.root / f'{name}-leaf.{ext}' for ext in ('csr', 'key', 'pem'))
            openssl('req', '-new', '-newkey', 'rsa:2048', '-nodes', '-config', cls.root / 'valid.cnf',
                    '-keyout', leaf_key, '-out', leaf_csr)
            openssl('x509', '-req', '-in', leaf_csr, '-CA', cert, '-CAkey', key,
                    '-CAcreateserial', '-days', '2', '-extfile', cls.root / 'valid.cnf',
                    '-extensions', 'server', '-out', leaf_cert)
            chain = cls.root / f'{name}-chain.pem'
            chain.write_bytes(leaf_cert.read_bytes() + cert.read_bytes())
            return cert, server((chain, leaf_key))

        cls.intermediate_ca, cls.intermediate = intermediate('intermediate', 'critical,')
        _, cls.malformed = intermediate('malformed', '')

    def setUp(self):
        for server in (self.https, self.ip, self.mixed, self.mixed_forbidden, self.constrained,
                       self.self_signed, self.http, self.intermediate, self.malformed):
            server.requests.clear()
            server.auth_required = True
            server.redirect = None
        self.url = f"https://localhost:{self.https.server_port}"
        self.http_url = f"http://127.0.0.1:{self.http.server_port}"

    def client(self, url=None, password=None, ca_file=None):
        client = phoenix_client.PhoenixClient(url or self.url, password=password, ca_file=ca_file)
        self.addCleanup(lambda: client.http.close())
        return client

    def cli(self, *args, **env):
        child_env = os.environ.copy()
        child_env.update(env)
        return subprocess.run(
            [sys.executable, str(Path(__file__).parents[1] / "phoenix-client.py"), *args],
            env=child_env, capture_output=True, text=True, timeout=10,
        )

    def test_verification_error_detection_finds_wrapped_ssl_errors(self):
        error = phoenix_client.httpx.ConnectError("connection failed")
        error.__cause__ = ssl.SSLCertVerificationError("certificate problem")
        self.assertTrue(phoenix_client._is_tls_verification_error(error))
        self.assertFalse(phoenix_client._is_tls_verification_error(
            phoenix_client.httpx.ConnectError("connection refused")))

    def test_default_verifies_all_local_hosts(self):
        for host in ("localhost", "127.0.0.1", "[::1]", "device.local", "remote.example"):
            with self.subTest(host=host):
                client = self.client(f"https://{host}:1234")
                self.assertIsInstance(client.verify, ssl.SSLContext)
                self.assertTrue(client.verify.check_hostname)
                self.assertEqual(client.verify.verify_mode, ssl.CERT_REQUIRED)
                flags = ssl.create_default_context().verify_flags
                flags |= getattr(ssl, 'VERIFY_X509_STRICT', 0)
                flags |= getattr(ssl, 'VERIFY_X509_PARTIAL_CHAIN', 0)
                self.assertEqual(client.verify.verify_flags, flags)

    def test_selected_ca_has_default_verification_flags_and_only_selected_roots(self):
        context = self.client(ca_file=str(self.ca)).verify
        expected = ssl.create_default_context().verify_flags
        expected |= getattr(ssl, 'VERIFY_X509_STRICT', 0)
        expected |= getattr(ssl, 'VERIFY_X509_PARTIAL_CHAIN', 0)
        self.assertEqual(context.verify_flags, expected)
        self.assertTrue(context.check_hostname)
        self.assertEqual(context.verify_mode, ssl.CERT_REQUIRED)
        self.assertEqual(context.cert_store_stats()['x509_ca'], 1)

    def test_strict_verification_rejects_malformed_intermediate(self):
        flag = getattr(ssl, 'VERIFY_X509_STRICT', 0)
        if not flag:
            self.skipTest('Python SSL does not expose X509_STRICT')
        url = f'https://localhost:{self.malformed.server_port}'
        client = self.client(url, password='test-password', ca_file=str(self.ca))
        with self.assertRaises(phoenix_client.httpx.ConnectError):
            client.check_auth()
        self.assertEqual(self.malformed.requests, [])
        control = self.client(url, password='test-password', ca_file=str(self.ca))
        control.verify.verify_flags &= ~flag
        self.assertTrue(control.check_auth()['authenticated'])

    def test_selected_intermediate_is_a_trust_anchor_with_partial_chain(self):
        flag = getattr(ssl, 'VERIFY_X509_PARTIAL_CHAIN', 0)
        if not flag:
            self.skipTest('Python SSL does not expose X509_PARTIAL_CHAIN')
        url = f'https://localhost:{self.intermediate.server_port}'
        control = self.client(url, password='test-password', ca_file=str(self.intermediate_ca))
        control.verify.verify_flags &= ~flag
        with self.assertRaises(phoenix_client.httpx.ConnectError):
            control.check_auth()
        self.assertEqual(self.intermediate.requests, [])
        client = self.client(url, password='test-password', ca_file=str(self.intermediate_ca))
        self.assertTrue(client.check_auth()['authenticated'])
        self.assertEqual(self.intermediate.requests, [('/api/auth/status', 'Bearer test-password')])

    def test_untrusted_ca_and_wrong_hostname_fail_before_bearer_is_delivered(self):
        for url, ca in ((self.url, None),
                        (self.url, str(self.self_signed_cert)),
                        (f"https://127.0.0.1:{self.https.server_port}", str(self.ca))):
            with self.subTest(url=url, ca=ca):
                client = self.client(url, password="test-password", ca_file=ca)
                with self.assertRaises(phoenix_client.httpx.ConnectError):
                    client.check_auth()
                self.assertEqual(self.https.requests, [])

    def test_local_dns_uses_the_same_ca_and_hostname_verification(self):
        getaddrinfo = socket.getaddrinfo

        def loopback(host, *args, **kwargs):
            if host in ("phoenix.local", "wrong.local"):
                host = "127.0.0.1"
            return getaddrinfo(host, *args, **kwargs)

        with patch("socket.getaddrinfo", side_effect=loopback):
            url = f"https://phoenix.local:{self.https.server_port}"
            with self.assertRaises(phoenix_client.httpx.ConnectError):
                self.client(url, password="test-password").check_auth()
            with self.assertRaises(phoenix_client.httpx.ConnectError):
                self.client(f"https://wrong.local:{self.https.server_port}",
                            password="test-password", ca_file=str(self.ca)).check_auth()
            self.assertEqual(self.https.requests, [])
            self.assertTrue(self.client(url, password="test-password", ca_file=str(self.ca))
                            .check_auth()["authenticated"])

    def test_ca_with_ip_name_constraints_accepts_matching_loopback_san(self):
        url = f"https://127.0.0.1:{self.ip.server_port}"
        client = self.client(url, password="test-password", ca_file=str(self.ca))
        self.assertTrue(client.check_auth()["authenticated"])
        self.assertEqual(self.ip.requests, [("/api/auth/status", "Bearer test-password")])

    def test_mixed_ip_sans_under_name_constrained_ca(self):
        for host in ('localhost', '127.0.0.1'):
            with self.subTest(host=host):
                url = f'https://{host}:{self.mixed.server_port}'
                self.assertTrue(self.client(url, password='test-password', ca_file=str(self.ca))
                                .check_auth()['authenticated'])
        self.assertEqual(self.mixed.requests, [('/api/auth/status', 'Bearer test-password')] * 2)

        # Every SAN is subject to the CA constraints, even when connecting by DNS.
        url = f'https://localhost:{self.mixed_forbidden.server_port}'
        with self.assertRaises(phoenix_client.httpx.ConnectError):
            self.client(url, password='test-password', ca_file=str(self.ipv4_ca)).check_auth()
        self.assertEqual(self.mixed_forbidden.requests, [])

    def test_mixed_ip_sans_verify_ipv6_hostname(self):
        class IPv6Server(_PhoenixServer):
            address_family = socket.AF_INET6

        try:
            server = IPv6Server(('::1', 0), _PhoenixHandler)
        except OSError as e:
            self.skipTest(f'IPv6 loopback unavailable: {e}')
        server.requests, server.auth_required, server.redirect = [], True, None
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(*map(str, self.mixed_cert))
        server.socket = context.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(thread.join)
        self.addCleanup(server.server_close)
        self.addCleanup(server.shutdown)
        url = f'https://[::1]:{server.server_port}'
        self.assertTrue(self.client(url, password='test-password', ca_file=str(self.ca))
                        .check_auth()['authenticated'])
        self.assertEqual(server.requests, [('/api/auth/status', 'Bearer test-password')])

    def test_explicit_self_signed_certificate_can_be_trusted(self):
        url = f"https://localhost:{self.self_signed.server_port}"
        with self.assertRaises(phoenix_client.httpx.ConnectError):
            self.client(url, password="test-password").check_auth()
        self.assertEqual(self.self_signed.requests, [])
        client = self.client(url, password="test-password", ca_file=str(self.self_signed_cert))
        self.assertTrue(client.check_auth()["authenticated"])

    def test_default_system_trust_is_shared_by_http_and_sse(self):
        factory = ssl.create_default_context
        with patch.dict(os.environ, {"SSL_CERT_FILE": str(self.ca)}), \
             patch.object(ssl, 'create_default_context', wraps=factory) as create_context:
            client = self.client(password='test-password')
            create_context.assert_called_once_with()
            client.ensure_authenticated()
            client.stream_until_complete('c', timeout=1)
        self.assertEqual(self.https.requests, [
            ('/api/auth/status', 'Bearer test-password'),
            ('/api/conversations/c/stream', 'Bearer test-password'),
        ])

    def test_selected_ca_is_exclusive_even_with_system_ca_environment(self):
        with patch.dict(os.environ, {"SSL_CERT_FILE": str(self.ca)}):
            client = self.client(password="test-password", ca_file=str(self.self_signed_cert))
            with self.assertRaises(phoenix_client.httpx.ConnectError):
                client.check_auth()
            with self.assertRaises(phoenix_client.httpx.ConnectError):
                client.stream_until_complete('c', timeout=1)
        self.assertEqual(self.https.requests, [])
        with patch.dict(os.environ, {"SSL_CERT_FILE": str(self.self_signed_cert)}):
            client = self.client(password="test-password", ca_file=str(self.ca))
            self.assertTrue(client.check_auth()["authenticated"])
        self.assertEqual(self.https.requests, [("/api/auth/status", "Bearer test-password")])

    def test_ambient_proxy_is_not_used_for_authenticated_https(self):
        proxy = f'http://127.0.0.1:{self.http.server_port}'
        with patch.dict(os.environ, {'HTTPS_PROXY': proxy, 'https_proxy': proxy,
                                    'ALL_PROXY': proxy, 'NO_PROXY': '', 'no_proxy': ''}):
            client = self.client(password='test-password', ca_file=str(self.ca))
            self.assertTrue(client.check_auth()['authenticated'])
        self.assertEqual(self.http.requests, [])
        self.assertEqual(self.https.requests, [('/api/auth/status', 'Bearer test-password')])

    def test_redirect_is_not_followed_to_another_origin(self):
        self.https.redirect = self.http_url + "/api/version"
        client = self.client(password="test-password", ca_file=str(self.ca))
        with self.assertRaises(phoenix_client.httpx.HTTPStatusError):
            client.get_version()
        self.assertEqual(self.https.requests, [("/api/version", "Bearer test-password")])
        self.assertEqual(self.http.requests, [])

    def test_ca_name_constraints_are_enforced(self):
        client = self.client(f"https://localhost:{self.constrained.server_port}",
                             password="test-password", ca_file=str(self.ca))
        with self.assertRaises(phoenix_client.httpx.ConnectError):
            client.check_auth()
        self.assertEqual(self.constrained.requests, [])

    def test_selected_ca_is_used_for_auth_reauth_and_sse(self):
        client = self.client(ca_file=str(self.ca))
        with patch("getpass.getpass", return_value="test-password") as prompt:
            client.ensure_authenticated()
        prompt.assert_called_once()
        result = client.stream_until_complete("c", timeout=1)
        self.assertEqual(result["conversation"]["state"], "awaiting_user_response")
        self.assertEqual(self.https.requests, [
            ("/api/auth/status", None),
            ("/api/auth/status", "Bearer test-password"),
            ("/api/conversations/c/stream", "Bearer test-password"),
        ])

    def test_sse_rejects_untrusted_server_without_sending_password(self):
        client = self.client(password="test-password")
        with self.assertRaises(phoenix_client.httpx.ConnectError):
            client.stream_until_complete("c", timeout=1)
        self.assertEqual(self.https.requests, [])

    def test_insecure_is_explicit_and_applies_to_auth_and_sse(self):
        with patch.dict(os.environ, {"PHOENIX_TLS_INSECURE": "1"}):
            client = self.client(password="test-password")
            client.ensure_authenticated()
            client.stream_until_complete("c", timeout=1)
        self.assertEqual(self.https.requests, [
            ("/api/auth/status", "Bearer test-password"),
            ("/api/conversations/c/stream", "Bearer test-password"),
        ])
        for value in ("", "0"):
            with self.subTest(value=value), patch.dict(os.environ, {"PHOENIX_TLS_INSECURE": value}):
                self.assertIsInstance(self.client().verify, ssl.SSLContext)
        for value in ("false", "true", "yes", " ", " 1 "):
            with self.subTest(value=value), patch.dict(os.environ, {"PHOENIX_TLS_INSECURE": value}):
                with self.assertRaisesRegex(phoenix_client.PhoenixError, "must be 1"):
                    self.client()

    def test_http_rejects_supplied_and_prompted_passwords_before_sending(self):
        for insecure in ("", "1"):
            with self.subTest(insecure=insecure), patch.dict(os.environ, {"PHOENIX_TLS_INSECURE": insecure}):
                with self.assertRaisesRegex(phoenix_client.PhoenixError, "Refusing.*HTTP"):
                    self.client(self.http_url, password="test-password")
                client = self.client(self.http_url)
                with patch("getpass.getpass") as prompt:
                    with self.assertRaisesRegex(phoenix_client.PhoenixError, "Refusing.*HTTP"):
                        client.ensure_authenticated()
                    prompt.assert_not_called()
        self.assertEqual(self.http.requests, [("/api/auth/status", None)] * 2)

    def test_uncredentialed_http_remains_available(self):
        self.http.auth_required = False
        client = self.client(self.http_url)
        client.ensure_authenticated()
        client.stream_until_complete('c', timeout=1)
        self.assertEqual(self.http.requests, [('/api/auth/status', None),
                                              ('/api/conversations/c/stream', None)])

    def test_invalid_images_fail_before_url_resolution_and_network(self):
        with tempfile.TemporaryDirectory() as temp:
            unsupported = Path(temp) / 'image.bmp'
            unsupported.write_bytes(b'not a supported image')
            unreadable = Path(temp) / 'directory.png'
            unreadable.mkdir()
            for path, error in ((unsupported, 'Unsupported image format'),
                                (unreadable, 'Cannot read image')):
                with self.subTest(path=path), \
                     patch.object(phoenix_client, '_resolve_api_url') as detect, \
                     patch('socket.socket') as socket_type, \
                     patch.object(phoenix_client, 'PhoenixClient') as client:
                    result = CliRunner().invoke(phoenix_client.main, ['-i', str(path), 'message'])
                    self.assertEqual(result.exit_code, 1, result.output)
                    self.assertIn(error, result.output)
                    detect.assert_not_called()
                    socket_type.assert_not_called()
                    client.assert_not_called()

    def test_valid_image_is_read_before_url_resolution_and_sent(self):
        with tempfile.TemporaryDirectory() as temp:
            image = Path(temp) / 'image.png'
            image.write_bytes(b'image bytes')

            def discover(api_url):
                image.unlink()
                return 'http://127.0.0.1:1234'

            with patch.object(phoenix_client, '_resolve_api_url', side_effect=discover), \
                 patch.object(phoenix_client, 'PhoenixClient') as client:
                client.return_value.verify = True
                client.return_value.create_conversation.return_value = {'id': 'c'}
                client.return_value.wait_for_response.return_value = {'messages': []}
                result = CliRunner().invoke(phoenix_client.main, ['-i', str(image), 'message'])
                self.assertEqual(result.exit_code, 0, result.output)
                sent = client.return_value.create_conversation.call_args.args[2]
                self.assertEqual(sent, [{'data': 'aW1hZ2UgYnl0ZXM=', 'media_type': 'image/png'}])

    def test_empty_ca_flag_fails_before_network(self):
        with patch('socket.socket') as socket_type, \
             patch.dict(os.environ, {'PHOENIX_TLS_CA_FILE': str(self.ca)}):
            result = CliRunner().invoke(phoenix_client.main, ['--api-url', self.url, '--ca-cert', '', '--version'])
            self.assertIsInstance(result.exception, phoenix_client.PhoenixError)
            self.assertIn('--ca-cert must not be empty', str(result.exception))
            socket_type.assert_not_called()

    def test_usage_errors_precede_url_resolution_and_network(self):
        cases = [
            (['--diff'], '--conversation'),
            (['--respond', 'q=a'], '--conversation'),
            (['--trajectory-export'], '--conversation'),
            (['-c', 'c', '--diff', '--usage'], 'Conflicting'),
            (['-c', 'c', '--diff', '--version'], 'Conflicting'),
            (['--list-conversations', '--search-conversations', 'q'], 'Conflicting'),
            (['--list-models', '--version'], 'Conflicting'),
            (['--search-limit', '3'], '--search-limit requires'),
            (['--search-conversations', 'q', '--search-limit', '-1'], '--search-limit must be non-negative'),
            (['--api-url', self.http_url, '--search-conversations', 'q', '--search-limit', '-1'], '--search-limit must be non-negative'),
            (['--version', 'message'], 'MESSAGE cannot be combined'),
            (['-c', 'c', '--respond', 'invalid'], 'Expected KEY=VALUE'),
            (['-c', 'c', '--respond', 'q='], 'Blank answer'),
            (['-c', 'c', '--respond-json', '{"q":""}'], 'Blank answer'),
            (['--timeout', '0', 'message'], '--timeout must'),
            (['--timeout', '-1', 'message'], '--timeout must'),
            *[(['--poll-interval', value, 'message'], '--poll-interval must')
              for value in ('-1', 'nan', 'inf', '-inf')],
            (['-c', 'c', '--respond-json', ''], 'not valid JSON'),
            (['-c', 'c', '--respond-json', '[]'], 'must be a JSON object'),
            *[(['-c', 'c', '--respond-json', json.dumps({'q': value})], 'answers must be strings')
              for value in (None, 3, 1.5, False, [], {})],
            (['-c', 'c', '--cancel-steer', ''], 'non-empty message id'),
            (['-c', 'c', '--continue'], 'needs a handoff'),
            ([], "Missing argument 'MESSAGE'"),
        ]
        for args, error in cases:
            with self.subTest(args=args), \
                 patch.object(phoenix_client, '_resolve_api_url') as detect, \
                 patch('socket.socket') as socket_type, \
                 patch.object(phoenix_client, 'PhoenixClient') as client:
                result = CliRunner().invoke(phoenix_client.main, args, input='')
                self.assertEqual(result.exit_code, 2, result.output)
                self.assertIn(error, result.output)
                detect.assert_not_called()
                socket_type.assert_not_called()
                client.assert_not_called()

    def test_tls_option_errors_precede_network(self):
        for env, ca in [({'PHOENIX_TLS_INSECURE': 'bad'}, []),
                        ({'PHOENIX_TLS_INSECURE': '1'}, ['--ca-cert', str(self.ca)]),
                        ({}, ['--ca-cert', str(self.root / 'missing.pem')])]:
            with self.subTest(env=env, ca=ca), patch.dict(os.environ, env), \
                 patch('socket.socket') as socket_type, \
                 patch.object(phoenix_client.httpx, 'Client') as http_client:
                result = CliRunner().invoke(phoenix_client.main, ['--api-url', self.url, '--version', *ca])
                self.assertIsInstance(result.exception, phoenix_client.PhoenixError)
                socket_type.assert_not_called()
                http_client.assert_not_called()

    def test_explicit_url_overrides_environment_and_http_dev_works(self):
        self.http.auth_required = False
        result = self.cli('--api-url', self.http_url, '--version', PHOENIX_API_URL=self.url)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.http.requests, [('/api/version', None)])
        self.assertEqual(self.https.requests, [])

    def test_explicit_empty_url_does_not_fall_back_to_environment(self):
        with patch.dict(os.environ, {'PHOENIX_API_URL': self.url}), \
             patch('socket.socket') as socket_type, \
             patch.object(phoenix_client.httpx, 'Client') as http_client:
            result = CliRunner().invoke(phoenix_client.main, ['--api-url', '', '--version'])
            self.assertIsInstance(result.exception, phoenix_client.PhoenixError)
            self.assertIn('API URL must be an HTTP(S) URL', str(result.exception))
            socket_type.assert_not_called()
            http_client.assert_not_called()

    def test_missing_or_stale_port_records_never_trigger_connections(self):
        with tempfile.TemporaryDirectory() as temp, socket.socket() as listener:
            root = Path(temp)
            listener.bind(('127.0.0.1', 0))
            listener.listen(1)
            listener.settimeout(0.1)
            shutil.copyfile(Path(__file__).parents[1] / 'phoenix-client.py', root / 'phoenix-client.py')
            port_file = root / '.phoenix.port'
            (root / '.vite.proxy').write_text(f'http://127.0.0.1:{listener.getsockname()[1]}')
            (root / '.phoenix.pid').write_text(str(os.getpid()))
            for record in (None, '', 'invalid', '0', str(listener.getsockname()[1])):
                with self.subTest(record=record):
                    if record is None:
                        port_file.unlink(missing_ok=True)
                    else:
                        port_file.write_text(record)
                    result = subprocess.run(
                        [sys.executable, str(root / 'phoenix-client.py'), '--version'],
                        env=os.environ.copy(), capture_output=True, text=True, timeout=10)
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn('--api-url', result.stderr)
                    self.assertIn('PHOENIX_API_URL', result.stderr)
                    with self.assertRaises(TimeoutError):
                        listener.accept()

    def test_port_zero_rejected_before_http_client_creation(self):
        for url in ('http://127.0.0.1:0', 'https://localhost:00000', 'https://[::1]:0'):
            with self.subTest(url=url), patch.object(phoenix_client.httpx, 'Client') as http_client, \
                 patch('socket.socket') as socket_type:
                result = CliRunner().invoke(phoenix_client.main, ['--api-url', url, '--version'])
                self.assertIsInstance(result.exception, phoenix_client.PhoenixError)
                self.assertIn('port 0', str(result.exception))
                http_client.assert_not_called()
                socket_type.assert_not_called()
        with patch.dict(os.environ, {'PHOENIX_API_URL': 'http://127.0.0.1:0'}), \
             patch.object(phoenix_client.httpx, 'Client') as http_client, \
             patch('socket.socket') as socket_type:
            result = CliRunner().invoke(phoenix_client.main, ['--version'])
            self.assertIsInstance(result.exception, phoenix_client.PhoenixError)
            self.assertIn('port 0', str(result.exception))
            http_client.assert_not_called()
            socket_type.assert_not_called()
        self.assertEqual(self.http.requests, [])
        self.assertEqual(self.https.requests, [])

    def test_negative_search_limit_is_rejected_before_any_request(self):
        client = self.client(self.http_url)
        with patch.object(client.http, 'get') as get:
            with self.assertRaisesRegex(phoenix_client.PhoenixError, 'non-negative'):
                client.search_conversations('q', -1)
            get.assert_not_called()
        result = self.cli('--api-url', self.http_url, '--search-conversations', 'q', '--search-limit', '-1')
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn('--search-limit must be non-negative', result.stderr)
        self.assertEqual(self.http.requests, [])

    def test_help_explains_ca_and_explicit_insecure_risk(self):
        result = CliRunner().invoke(phoenix_client.main, ['--help'])
        self.assertEqual(result.exit_code, 0, result.output)
        help_text = ' '.join(result.output.split())
        for text in ('--api-url', 'PHOENIX_API_URL', 'no automatic discovery', '--ca-cert',
                     'PHOENIX_TLS_CA_FILE', 'PHOENIX_TLS_INSECURE=1', 'hostname', 'impostors'):
            self.assertIn(text, help_text)

    def test_invalid_ca_and_url_fail_without_a_request(self):
        invalid = self.root / "invalid.pem"
        invalid.write_text("not a certificate")
        for ca in (invalid, self.root / "missing.pem"):
            with self.subTest(ca=ca), self.assertRaisesRegex(phoenix_client.PhoenixError, "Cannot load TLS CA"):
                self.client(ca_file=str(ca))
        for url in ("http://user:secret@localhost", "https://localhost?key=value",
                    "https://localhost/#part", "https://localhost?", "https://localhost#",
                    "file://localhost", "https://localhost:abc"):
            with self.subTest(url=url), self.assertRaises(phoenix_client.PhoenixError):
                self.client(url)
        with patch.dict(os.environ, {"PHOENIX_TLS_INSECURE": "1"}):
            with self.assertRaisesRegex(phoenix_client.PhoenixError, "not both"):
                self.client(ca_file=str(self.ca))
        self.assertEqual(self.https.requests, [])

    def test_cli_ca_flag_env_precedence_errors_and_insecure_warning(self):
        failed = self.cli("--api-url", self.url, "--version", PHOENIX_PASSWORD="test-password")
        self.assertNotEqual(failed.returncode, 0)
        self.assertIn("TLS verification failed", failed.stderr)
        self.assertIn("--ca-cert", failed.stderr)
        self.assertEqual(self.https.requests, [])
        for options, environment in (
            (("--ca-cert", str(self.ca)), {}),
            ((), {"PHOENIX_TLS_CA_FILE": str(self.ca)}),
            (("--ca-cert", str(self.ca)), {"PHOENIX_TLS_CA_FILE": str(self.root / "missing.pem")}),
        ):
            with self.subTest(options=options, environment=environment):
                result = self.cli("--api-url", self.url, "--version", *options,
                                  PHOENIX_PASSWORD="test-password", **environment)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(json.loads(result.stdout.splitlines()[-1])["version"], "test")
        result = self.cli("--version", "--ca-cert", str(self.ca), "--password", "test-password",
                          PHOENIX_API_URL=self.url)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.https.requests[-1], ("/api/version", "Bearer test-password"))
        result = self.cli("--api-url", self.url, "--version", PHOENIX_TLS_INSECURE="1",
                          PHOENIX_PASSWORD="test-password")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("verification disabled", result.stderr)
        self.assertEqual(self.https.requests[-1], ("/api/version", "Bearer test-password"))
        for env in ({}, {'PHOENIX_TLS_CA_FILE': str(self.ca)}, {'PHOENIX_TLS_INSECURE': '1'}):
            with self.subTest(empty_ca_env=env):
                before = list(self.https.requests)
                empty = self.cli('--api-url', self.url, '--version', '--ca-cert', '',
                                 PHOENIX_PASSWORD='test-password', **env)
                self.assertNotEqual(empty.returncode, 0)
                self.assertIn('--ca-cert must not be empty', empty.stderr)
                self.assertEqual(self.https.requests, before)
        with patch.dict(os.environ, {'PHOENIX_TLS_CA_FILE': str(self.ca)}):
            with self.assertRaisesRegex(phoenix_client.PhoenixError, '--ca-cert must not be empty'):
                self.client(ca_file='')
        conflict = self.cli("--api-url", self.url, "--version", "--ca-cert", str(self.ca),
                            PHOENIX_TLS_INSECURE="1")
        self.assertNotEqual(conflict.returncode, 0)
        self.assertIn("not both", conflict.stderr)
        invalid = self.cli("--api-url", self.url, "--version", PHOENIX_TLS_CA_FILE=str(self.root / "missing.pem"))
        self.assertNotEqual(invalid.returncode, 0)
        self.assertIn("Cannot load TLS CA file", invalid.stderr)
        no_http_password = self.cli("--api-url", self.http_url, "--version", PHOENIX_PASSWORD="test-password")
        self.assertNotEqual(no_http_password.returncode, 0)
        self.assertIn("Refusing to send a password over HTTP", no_http_password.stderr)
        self.assertEqual(self.http.requests, [])


class PhoenixClientRemovedWakeTests(unittest.TestCase):
    def test_client_has_no_wake_methods(self):
        self.assertFalse(hasattr(phoenix_client.PhoenixClient, "get_wake_status"))
        self.assertFalse(hasattr(phoenix_client.PhoenixClient, "cancel_wake"))

    def test_help_does_not_advertise_removed_wake_options(self):
        result = CliRunner().invoke(phoenix_client.main, ["--help"])
        self.assertEqual(result.exit_code, 0, result.output)
        self.assertNotIn("--wake-status", result.output)
        self.assertNotIn("--wake-cancel", result.output)

    def test_removed_wake_options_are_rejected_before_client_creation(self):
        for args in (["--wake-status"], ["--wake-cancel", "contract"]):
            with self.subTest(args=args):
                with patch.object(phoenix_client, "PhoenixClient") as client:
                    result = CliRunner().invoke(
                        phoenix_client.main, ["-c", "conversation", *args]
                    )
                    self.assertEqual(result.exit_code, 2, result.output)
                    self.assertIn("No such option", result.output)
                    self.assertIn(args[0], result.output)
                    client.assert_not_called()


class PhoenixClientStateTests(unittest.TestCase):
    def test_poll_raises_nested_recoverable_continuation_failure_message(self):
        client = phoenix_client.PhoenixClient("http://localhost:1")
        client.get_messages = Mock(
            return_value={
                "conversation": {
                    "state": {
                        "type": "recoverable_continuation_failure",
                        "failure": {"message": "summary request failed"},
                    }
                },
                "messages": [],
            }
        )
        self.addCleanup(client.http.close)

        with self.assertRaisesRegex(phoenix_client.PhoenixError, "summary request failed"):
            client.poll_until_complete("conversation", timeout=1, interval=0)

    def test_stream_init_raises_recoverable_continuation_failure(self):
        client = phoenix_client.PhoenixClient("http://localhost:1")
        self.addCleanup(client.http.close)
        source = Mock()
        source.iter_sse.return_value = [
            Mock(
                event="init",
                data='{"conversation":{"state":{"type":"recoverable_continuation_failure","failure":{"message":"failed before reconnect"}}},"messages":[]}',
            )
        ]
        context = Mock()
        context.__enter__ = Mock(return_value=source)
        context.__exit__ = Mock(return_value=False)

        with unittest.mock.patch.object(phoenix_client, "connect_sse", return_value=context):
            with self.assertRaisesRegex(phoenix_client.PhoenixError, "failed before reconnect"):
                client.stream_until_complete("conversation", timeout=1)

    def test_state_helpers_parse_tagged_state_payloads(self):
        state = {
            "type": "recoverable_continuation_failure",
            "failure": {"message": "provider unavailable"},
        }
        self.assertEqual(
            phoenix_client._state_kind(state),
            "recoverable_continuation_failure",
        )
        self.assertEqual(
            phoenix_client._state_error_message(state, "fallback"),
            "provider unavailable",
        )


class PhoenixClientQuestionIdentityTests(unittest.TestCase):
    def setUp(self):
        self.client = phoenix_client.PhoenixClient("http://localhost:1")
        self.addCleanup(self.client.http.close)
        self.client.http.post = Mock()
        self.request_id = "9177feef-09df-4a32-9130-4f282e1a7bd1"
        self.answers = {"Which option?": "First"}

    def test_answer_sends_request_identity(self):
        self.client.respond_to_question("conversation", self.answers, self.request_id)
        self.client.http.post.assert_called_once_with(
            "http://localhost:1/api/conversations/conversation/respond",
            json={"answers": self.answers, "request_id": self.request_id},
        )

    def test_dismiss_sends_request_identity(self):
        self.client.dismiss_question("conversation", self.request_id)
        self.client.http.post.assert_called_once_with(
            "http://localhost:1/api/conversations/conversation/dismiss-question",
            json={"request_id": self.request_id},
        )

    def test_legacy_answer_omits_request_identity(self):
        self.client.respond_to_question("conversation", self.answers)
        self.client.http.post.assert_called_once_with(
            "http://localhost:1/api/conversations/conversation/respond",
            json={"answers": self.answers},
        )

    def test_legacy_dismiss_preserves_bodyless_post(self):
        self.client.dismiss_question("conversation")
        self.client.http.post.assert_called_once_with(
            "http://localhost:1/api/conversations/conversation/dismiss-question"
        )

    def test_malformed_identity_is_rejected_before_post(self):
        for request_id in ("", " \t\n", False, 1, [], {}):
            for action in ("answer", "dismiss"):
                with self.subTest(request_id=request_id, action=action):
                    with self.assertRaisesRegex(
                        phoenix_client.click.UsageError, "request_id.*non-empty string"
                    ):
                        if action == "answer":
                            self.client.respond_to_question(
                                "conversation", self.answers, request_id
                            )
                        else:
                            self.client.dismiss_question("conversation", request_id)
                    self.client.http.post.assert_not_called()

    def invoke_interaction(self, state, args):
        self.client.ensure_authenticated = Mock()
        self.client.get_conversation = Mock(
            return_value={"id": "conversation", "state": state}
        )
        with patch.object(phoenix_client, "PhoenixClient", return_value=self.client):
            return CliRunner().invoke(
                phoenix_client.main,
                ["--api-url", "http://localhost:1", "-c", "conversation", *args],
            )

    def test_cli_threads_pending_identity_for_answers_and_dismissal(self):
        state = {
            "type": "awaiting_user_response",
            "request_id": self.request_id,
            "questions": [{"question": "Which option?"}],
        }
        for args, endpoint, payload in (
            (["--respond", "Which option?=First"], "respond", {"answers": self.answers}),
            (
                ["--respond-json", '{"Which option?": "First"}'],
                "respond",
                {"answers": self.answers},
            ),
            (["--dismiss-question"], "dismiss-question", {}),
        ):
            with self.subTest(args=args):
                self.client.http.post.reset_mock()
                result = self.invoke_interaction(state, args)
                self.assertEqual(result.exit_code, 0, result.output)
                self.client.http.post.assert_called_once_with(
                    f"http://localhost:1/api/conversations/conversation/{endpoint}",
                    json={**payload, "request_id": self.request_id},
                )

    def test_cli_preserves_legacy_absence(self):
        for identity in ({}, {"request_id": None}):
            state = {
                "type": "awaiting_user_response",
                "questions": [{"question": "Which option?"}],
                **identity,
            }
            for args, endpoint, kwargs in (
                (
                    ["--respond", "Which option?=First"],
                    "respond",
                    {"json": {"answers": self.answers}},
                ),
                (["--dismiss-question"], "dismiss-question", {}),
            ):
                with self.subTest(identity=identity, args=args):
                    self.client.http.post.reset_mock()
                    result = self.invoke_interaction(state, args)
                    self.assertEqual(result.exit_code, 0, result.output)
                    self.client.http.post.assert_called_once_with(
                        f"http://localhost:1/api/conversations/conversation/{endpoint}",
                        **kwargs,
                    )

    def test_cli_rejects_malformed_pending_identity(self):
        for request_id in ("", " \t\n", False, 1, [], {}):
            state = {
                "type": "awaiting_user_response",
                "request_id": request_id,
                "questions": [{"question": "Which option?"}],
            }
            for args in (
                ["--respond", "Which option?=First"],
                ["--dismiss-question"],
            ):
                with self.subTest(request_id=request_id, args=args):
                    result = self.invoke_interaction(state, args)
                    self.assertEqual(result.exit_code, 2, result.output)
                    self.assertIn("request_id must be a non-empty string", result.output)
                    self.client.http.post.assert_not_called()


class PhoenixClientAccessPlanTests(unittest.TestCase):
    def test_format_puts_the_default_plan_first_and_starred(self):
        model = {
            "default_access_plan": "codex",
            "access_plans": [{"plan": "openai"}, {"plan": "codex"}],
        }
        self.assertEqual(phoenix_client.format_model_access_plans(model), "codex*, openai")
        self.assertEqual(phoenix_client.format_model_access_plans({"id": "old"}), "")

    def test_list_models_shows_each_model_plans(self):
        models = {
            "default": "gpt-6.2-sol",
            "models": [
                {
                    "id": "gpt-6.2-sol",
                    "provider": "openai",
                    "description": "d",
                    "default_access_plan": "codex",
                    "access_plans": [{"plan": "codex"}, {"plan": "openai"}],
                }
            ],
        }
        with patch.object(phoenix_client, "PhoenixClient") as client:
            client.return_value.get_models.return_value = models
            result = CliRunner().invoke(phoenix_client.main, ["--api-url", "http://localhost:1", "--list-models"])
        self.assertEqual(result.exit_code, 0, result.output)
        self.assertIn("via codex*, openai", result.output)

    def test_create_sends_access_plan_only_when_given(self):
        client = phoenix_client.PhoenixClient("http://localhost:1")
        self.addCleanup(client.http.close)
        client.http = Mock()
        client.http.post.return_value.json.return_value = {"conversation": {"id": "c"}}
        client.create_conversation("/tmp", "hi", [], model="m", access_plan="openai")
        self.assertEqual(client.http.post.call_args.kwargs["json"]["access_plan"], "openai")
        client.create_conversation("/tmp", "hi", [], model="m")
        self.assertNotIn("access_plan", client.http.post.call_args.kwargs["json"])


if __name__ == "__main__":
    unittest.main()
