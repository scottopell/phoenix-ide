"""Unit tests only: loopback stdlib HTTP, no candidate, model or ledger fabrication.

Small SQLite stand-ins below test verifier rejection/encoding, NOT migrations or
runtime delivery. They deliberately are not authentic201 exports or receipts.
"""
from contextlib import closing, contextmanager
import importlib.util
import hashlib
from http.client import HTTPConnection
from http.server import HTTPServer
from io import BytesIO
import json
from pathlib import Path
from queue import Queue
import sqlite3
import sys
import tempfile
from threading import Thread
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parents[2] / 'docs/qa/systemd-prefix65-to202'


def load(name):
    spec = importlib.util.spec_from_file_location('runtime_unit_' + name, SCRIPTS / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


with patch.dict(sys.modules, {'binding': load('binding')}):
    probe = load('runtime_probe')


PLAN = {'spawning_parent': 'original', 'successor': 'successor', 'child': 'child',
        'prior_run': 'child', 'instruction': 'SYNTHETIC-FOLLOWUP', 'kickoff': 'SYNTHETIC-KICKOFF',
        'result': 'SYNTHETIC-RESULT', 'call_id': 'probe-parent-call'}


def request(text, tools=()):
    return {'model': 'claude-sonnet-4-6', 'stream': True,
            'messages': [{'role': 'user', 'content': text}], 'tools': [{'name': t} for t in tools]}


class ProtocolTests(unittest.TestCase):
    def test_fixture_model_pins_must_match_selected_catalog(self):
        plan = dict(PLAN, catalog='current-main')
        rows = [dict(model='claude-sonnet-5-5', product_conversation_id='product',
                     continued_in_conv_id=PLAN['successor'], parent_conversation_id=PLAN['spawning_parent'])
                for _ in range(3)]
        prior = dict(child_conversation_id=PLAN['child'], terminal_cause='submit_result',
                     parent_accepted_at_unix_micros=1)
        for bad_index in (None, 0, 1, 2):
            actual = [dict(row) for row in rows]
            if bad_index is not None:
                actual[bad_index]['model'] = 'claude-sonnet-4-6'
            with patch.object(probe, 'read_db') as read:
                db = read.return_value.__enter__.return_value
                db.execute.return_value.fetchone.side_effect = [*actual, prior, (1,)]
                if bad_index is None:
                    probe.fixture_check('unused', plan)
                else:
                    with self.assertRaisesRegex(RuntimeError, 'fixture models'):
                        probe.fixture_check('unused', plan)

    def test_catalog_is_explicit_and_wrong_model_permanently_fails(self):
        self.assertEqual(probe.catalog_model(PLAN), 'claude-sonnet-4-6')
        private = dict(PLAN, catalog='current-main')
        self.assertEqual(probe.catalog_model(private), 'claude-sonnet-5-5')
        for bad in ('gpt-6.2-sol', 'latest', None, []):
            with self.subTest(bad=bad), self.assertRaisesRegex(RuntimeError, 'catalog'):
                probe.Script(dict(PLAN, catalog=bad))
        for plan, wrong in ((PLAN, 'claude-sonnet-5-5'), (private, 'claude-sonnet-4-6'),
                            (private, 'gpt-6.2-sol')):
            script = probe.Script(plan)
            payload = request(PLAN['kickoff'], ['continue_subagent'])
            payload['model'] = wrong
            with self.assertRaisesRegex(RuntimeError, 'model/stream'):
                script.respond(payload)
            self.assertEqual(script.step, 0)
            payload['model'] = probe.catalog_model(plan)
            with self.assertRaisesRegex(RuntimeError, 'permanently failed'):
                script.respond(payload)

    def test_full_script_and_no_hidden_fourth_request(self):
        script = probe.Script(PLAN)
        parent = script.respond(request(PLAN['kickoff'], ['continue_subagent'])).decode()
        self.assertIn('event: message_stop', parent)
        self.assertIn('continue_subagent', parent)
        self.assertIn('input_json_delta', parent)
        self.assertIn('after_run_id', parent)
        child = script.respond(request(PLAN['instruction'], ['submit_result'])).decode()
        self.assertIn('submit_result', child)
        result = request([{'type': 'tool_result', 'tool_use_id': PLAN['call_id'], 'content': PLAN['result']}])
        self.assertIn('end_turn', script.respond(result).decode())
        with self.assertRaisesRegex(RuntimeError, 'extra provider'):
            script.respond(result)
        self.assertEqual(script.step, 3)

    def test_unexpected_requests_do_not_advance_script(self):
        for bad in (request('wrong', ['continue_subagent']), request(PLAN['kickoff']),
                    dict(request(PLAN['kickoff'], ['continue_subagent']), stream=False)):
            script = probe.Script(PLAN)
            with self.assertRaises(RuntimeError):
                script.respond(bad)
            self.assertEqual(script.step, 0)

    def test_wrong_result_call_and_error_are_not_delivery(self):
        for change in ({'tool_use_id': 'other'}, {'is_error': True}, {'content': 'wrong'}):
            script = probe.Script(PLAN)
            script.step = 2
            block = dict(type='tool_result', tool_use_id=PLAN['call_id'], content=PLAN['result'])
            block.update(change)
            with self.assertRaisesRegex(RuntimeError, 'exact successful'):
                script.respond(request([block]))
            self.assertEqual(script.step, 2)

    def test_unexpected_request_permanently_poisons_provider(self):
        script = probe.Script(PLAN)
        with self.assertRaisesRegex(RuntimeError, 'unexpected parent'):
            script.respond(request('unrelated request', ['continue_subagent']))
        with self.assertRaisesRegex(RuntimeError, 'permanently failed'):
            script.respond(request(PLAN['kickoff'], ['continue_subagent']))
        self.assertEqual(script.step, 0)

    def test_text_stream_matches_parser_delta_contract(self):
        wire = probe.sse({'type': 'text', 'text': 'final synthetic text'}, 'synthetic', 2).decode()
        events = [json.loads(line[6:]) for line in wire.splitlines() if line.startswith('data: ')]
        start = next(e for e in events if e['type'] == 'content_block_start')
        delta = next(e for e in events if e['type'] == 'content_block_delta')
        self.assertEqual(start['content_block'], {'type': 'text', 'text': ''})
        self.assertEqual(delta['delta'], {'type': 'text_delta', 'text': 'final synthetic text'})
        self.assertEqual(events[-1]['type'], 'message_stop')

    def test_endpoint_restrictions(self):
        self.assertEqual(probe.loopback_url('http://127.0.0.1:1234').port, 1234)
        for bad in ('http://localhost:1234', 'http://0.0.0.0:1234', 'https://127.0.0.1:1234',
                    'http://127.0.0.1:1234/path', 'http://user@127.0.0.1:1234',
                    'http://127.0.0.1:1234?x=1', 'http://127.0.0.1'):
            with self.subTest(url=bad), self.assertRaises(RuntimeError):
                probe.loopback_url(bad)

    def test_redirects_cannot_escape_loopback(self):
        with self.assertRaisesRegex(RuntimeError, 'redirects'):
            probe.NoRedirect().redirect_request(None, None, 302, '', {}, 'https://example.invalid')

    def test_plan_requires_distinct_fixture_and_markers(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'plan.json'
            path.write_text(json.dumps(PLAN))
            self.assertEqual(probe.plan_load(path), PLAN)
            path.write_text(json.dumps(dict(PLAN, child=PLAN['successor'])))
            with self.assertRaisesRegex(RuntimeError, 'distinct'):
                probe.plan_load(path)


class ProviderHTTPTests(unittest.TestCase):
    @contextmanager
    def provider(self, plan=PLAN):
        ready = Queue()
        failures = []

        class TestServer(HTTPServer):
            def serve_forever(self):
                ready.put(self)
                super().serve_forever(poll_interval=0.01)

        with tempfile.TemporaryDirectory() as tmp, patch.object(probe, 'disposable_fixture_guard'), \
                patch.object(probe, 'HTTPServer', TestServer):
            root = Path(tmp)
            log = root / 'provider.jsonl'

            def run():
                try:
                    probe.serve(plan, log, 0, database=root / 'runtime.sqlite',
                                data_dir=root, receipt=root / 'unit-receipt')
                except Exception as error:
                    failures.append(error)
                    ready.put(None)

            thread = Thread(target=run, daemon=True)
            thread.start()
            server = ready.get(timeout=5)
            self.assertIsNotNone(server, failures)

            def exchange(method, path, body=None, headers=None):
                with closing(HTTPConnection(*server.server_address, timeout=5)) as client:
                    client.request(method, path, body=body, headers=headers or {})
                    response = client.getresponse()
                    return response.status, response.getheader('Content-Type'), response.read()

            try:
                yield exchange, lambda: [json.loads(line) for line in log.read_text().splitlines()]
            finally:
                server.shutdown()
                thread.join(timeout=5)
                self.assertFalse(thread.is_alive())
                self.assertEqual(failures, [])

    def test_private_current_catalog_discovery_matches_all_inferences(self):
        plan = dict(PLAN, catalog='current-main')
        with self.provider(plan) as (exchange, records):
            status, _, body = exchange('GET', '/v1/models')
            self.assertEqual(status, 200)
            self.assertEqual(json.loads(body), {'data': [{'id': 'claude-sonnet-5-5'}]})
            triplet = [request(PLAN['kickoff'], ['continue_subagent']),
                       request(PLAN['instruction'], ['submit_result']),
                       request([{'type': 'tool_result', 'tool_use_id': PLAN['call_id'],
                                 'content': PLAN['result']}])]
            for payload in triplet:
                payload['model'] = 'claude-sonnet-5-5'
                status, _, body = exchange('POST', '/v1/messages', json.dumps(payload))
                self.assertEqual(status, 200)
                self.assertIn(b'claude-sonnet-5-5', body)
            self.assertEqual(len(records()), 4)

    def test_real_discovery_and_three_inferences_are_separate(self):
        with self.provider() as (exchange, records):
            for _ in range(2):
                status, content_type, body = exchange('GET', '/v1/models')
                self.assertEqual((status, content_type), (200, 'application/json'))
                self.assertEqual(json.loads(body), {'data': [{'id': 'claude-sonnet-4-6'}]})
            triplet = [request(PLAN['kickoff'], ['continue_subagent']),
                       request(PLAN['instruction'], ['submit_result']),
                       request([{'type': 'tool_result', 'tool_use_id': PLAN['call_id'],
                                 'content': PLAN['result']}])]
            for payload in triplet:
                status, content_type, body = exchange('POST', '/v1/messages', json.dumps(payload))
                self.assertEqual((status, content_type), (200, 'text/event-stream'))
                self.assertIn(b'event: message_stop', body)
            log = records()
            self.assertEqual([row['event'] for row in log[:2]], ['model_discovery'] * 2)
            self.assertTrue(all('step' not in row and 'request' not in row for row in log[:2]))
            self.assertEqual([row['step'] for row in log[2:]], [1, 2, 3])
            self.assertEqual([row['request'] for row in log[2:]], triplet)
            self.assertEqual(exchange('POST', '/v1/messages', json.dumps(triplet[-1]))[0], 400)
            self.assertEqual(records()[-1]['step'], 3)
            self.assertEqual(exchange('GET', '/v1/models')[0], 400)

    def test_other_methods_paths_and_discovery_bodies_poison_script(self):
        for method, path, body, headers in (
                ('GET', '/v1/messages', None, {}),
                ('GET', '/v1/models?limit=1', None, {}),
                ('GET', '/v1/models/', None, {}),
                ('GET', '/health', None, {}),
                ('GET', '/v1/models', 'x', {}),
                ('GET', '/v1/models', None, {'Transfer-Encoding': 'chunked'}),
                ('HEAD', '/v1/models', None, {}),
                ('PUT', '/v1/models', None, {}),
                ('POST', '/v1/models', '{}', {})):
            with self.subTest(method=method, path=path, body=body, headers=headers), \
                    self.provider() as (exchange, records):
                self.assertGreaterEqual(exchange(method, path, body, headers)[0], 400)
                self.assertEqual(records()[0]['step'], 0)
                self.assertEqual(records()[0]['method'], method)
                self.assertEqual(records()[0]['path'], path)
                self.assertEqual(exchange('GET', '/v1/models')[0], 400)
                status, _, response = exchange('POST', '/v1/messages',
                                              json.dumps(request(PLAN['kickoff'], ['continue_subagent'])))
                self.assertEqual(status, 400)
                self.assertIn('permanently failed', json.loads(response)['error'])
                self.assertEqual(records()[-1]['step'], 0)


class DisposableGuardTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name).resolve()
        self.root.chmod(0o700)
        self.database = self.root / 'runtime.sqlite'
        self.database.touch(mode=0o600)
        self.receipt = self.root / 'synthetic-fixture-receipt.json'
        self.marker = self.root / '.phoenix-runtime-probe-isolated'
        # Unit-only assertions; never exported as provenance or a real receipt.
        self.proof = {'format': 'phoenix-synthetic-runtime-fixture-v1', 'synthetic_fixture': True,
                      'data_dir': str(self.root), 'database': str(self.database),
                      'plan_sha256': hashlib.sha256(json.dumps(PLAN, sort_keys=True).encode()).hexdigest(),
                      'genuine201': {'binary_sha256': 'a' * 64, 'database_sha256': 'b' * 64,
                                     'evidence': ['UNIT TEST ONLY: not authentic provenance']}}
        self.write_assertions()

    def write_assertions(self):
        self.receipt.write_text(json.dumps(self.proof))
        self.receipt.chmod(0o600)
        self.marker.write_text(json.dumps({'format': 'phoenix-disposable-synthetic-runtime-v1',
                                          'receipt_sha256': probe.binding.digest(self.receipt)}))
        self.marker.chmod(0o600)

    def guard(self, database=None):
        return probe.disposable_fixture_guard(database or self.database, PLAN, self.root, self.receipt)

    def test_historical_guard_refusal_blocks_provider_and_drive_before_io(self):
        with patch.object(probe, 'guest_guard', side_effect=RuntimeError('not disposable')) as guard, \
                patch.object(probe, 'HTTPServer') as server, patch.object(probe, 'process_check') as process, \
                patch.object(probe, 'private_output') as output, patch.object(probe, 'build_opener') as opener:
            with self.assertRaisesRegex(RuntimeError, 'not disposable'):
                probe.serve(PLAN, self.root / 'provider.jsonl', 1234, database=self.database,
                            data_dir=self.root, receipt=self.receipt)
            with self.assertRaisesRegex(RuntimeError, 'not disposable'):
                probe.drive(self.database, PLAN, 'http://127.0.0.1:1234', 123, {},
                            data_dir=self.root, receipt=self.receipt)
            self.assertEqual(guard.call_count, 2)
            server.assert_not_called()
            process.assert_not_called()
            output.assert_not_called()
            opener.assert_not_called()

    def test_explicit_private_assertions_required(self):
        with patch.object(probe, 'guest_guard') as guard:
            self.assertEqual(self.guard(), self.proof)
            guard.assert_called_once_with()
            self.marker.unlink()
            with self.assertRaises(FileNotFoundError):
                self.guard()

    def test_synthetic_false_changed_plan_and_missing_provenance_refused(self):
        for change, reason in (({'synthetic_fixture': False}, 'synthetic fixture'),
                               ({'plan_sha256': '0' * 64}, 'bind this plan'),
                               ({'genuine201': {}}, 'provenance')):
            with self.subTest(change=change), patch.object(probe, 'guest_guard'):
                original = dict(self.proof)
                self.proof.update(change)
                self.write_assertions()
                with self.assertRaisesRegex(RuntimeError, reason):
                    self.guard()
                self.proof = original

    def test_unexpected_database_and_symlink_refused(self):
        with patch.object(probe, 'guest_guard'):
            with self.assertRaisesRegex(RuntimeError, 'unexpected database'):
                self.guard(self.root / 'prod.db')
            target = self.root / 'other.sqlite'
            self.database.rename(target)
            self.database.symlink_to(target)
            with self.assertRaisesRegex(RuntimeError, 'unexpected database'):
                self.guard()

    def test_insecure_permissions_and_marker_binding_refused(self):
        with patch.object(probe, 'guest_guard'):
            self.database.chmod(0o644)
            with self.assertRaisesRegex(RuntimeError, '0600'):
                self.guard()
            self.database.chmod(0o600)
            self.receipt.write_text(self.receipt.read_text() + '\n')
            with self.assertRaisesRegex(RuntimeError, 'marker mismatch'):
                self.guard()
            self.root.chmod(0o755)
            with self.assertRaisesRegex(RuntimeError, '0700'):
                self.guard()

    def test_private_output_0600_and_no_overwrite_or_symlink(self):
        output = self.root / 'provider.jsonl'
        with probe.private_output(output) as log:
            log.write('synthetic unit log')
        self.assertEqual(output.stat().st_mode & 0o777, 0o600)
        with self.assertRaises(FileExistsError), probe.private_output(output):
            pass
        link = self.root / 'link.jsonl'
        link.symlink_to(output)
        with self.assertRaises(FileExistsError), probe.private_output(link):
            pass
        self.assertEqual(output.read_text(), 'synthetic unit log')


class SnapshotTests(unittest.TestCase):
    def test_missing_database_is_not_created(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'absent.sqlite'
            with self.assertRaises(sqlite3.OperationalError):
                probe.snapshot(path, [])
            self.assertFalse(path.exists())

    def test_exact_ledger_and_lossless_rows_and_readonly(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'special?#.sqlite'
            with closing(sqlite3.connect(path)) as db, db:
                db.executescript('CREATE TABLE _migrations(version INTEGER,name TEXT); CREATE TABLE t(x BLOB,y TEXT);')
                db.execute('INSERT INTO t VALUES (?,?)', (b'\x00\xff', 'text'))
            before_bytes = path.read_bytes()
            snapshot = probe.snapshot(path, [])
            self.assertEqual(snapshot['tables']['t']['rows'], [[{'blob_hex': '00ff'}, 'text']])
            self.assertEqual(path.read_bytes(), before_bytes)
            with self.assertRaisesRegex(RuntimeError, 'ledger'):
                probe.snapshot(path, [[201, 'not-an-authentic-ledger']])
            with probe.read_db(path) as db, self.assertRaises(sqlite3.OperationalError):
                db.execute('DELETE FROM t')
            self.assertEqual(path.read_bytes(), before_bytes)

    def test_changed_rows_fail_preservation_check(self):
        # Empty approved list intentionally tests comparison logic only.
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / 'standin.sqlite'
            with closing(sqlite3.connect(path)) as db, db:
                db.executescript('CREATE TABLE _migrations(version INTEGER,name TEXT); CREATE TABLE t(x TEXT);')
            before = probe.snapshot(path, [])
            self.assertEqual(probe.compare_migration(path, before, [])['tables'], before['tables'])
            with closing(sqlite3.connect(path)) as db, db:
                db.execute("INSERT INTO t VALUES ('changed')")
            with self.assertRaisesRegex(RuntimeError, 'persisted rows'):
                probe.compare_migration(path, before, [])


class DeliveryTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.path = Path(self.tmp.name) / 'verifier-standin.sqlite'
        self.origin = 'invoking-\u00e9'
        self.answer = f'tool-result:{len(self.origin.encode())}:{self.origin}:{PLAN["call_id"]}'
        self.db = sqlite3.connect(self.path)
        self.addCleanup(self.db.close)
        self.db.executescript('''
            CREATE TABLE conversations(id TEXT,parent_conversation_id TEXT);
            CREATE TABLE sub_agent_runs(run_id TEXT,child_conversation_id TEXT,batch_id TEXT,
                predecessor_run_id TEXT,terminal_cause TEXT,parent_accepted_at_unix_micros INTEGER);
            CREATE TABLE sub_agent_batches(batch_id TEXT,parent_conversation_id TEXT,
                origin_assistant_message_id TEXT,origin_tool_use_id TEXT);
            CREATE TABLE messages(message_id TEXT,conversation_id TEXT,message_type TEXT,content TEXT,origin_kind TEXT);
        ''')
        self.db.execute('INSERT INTO conversations VALUES (?,?)', (PLAN['child'], PLAN['spawning_parent']))
        self.db.execute('INSERT INTO sub_agent_runs VALUES (?,?,?,?,?,?)',
                        ('new-run', PLAN['child'], 'new-run', PLAN['prior_run'], 'submit_result', 123))
        self.db.execute('INSERT INTO sub_agent_batches VALUES (?,?,?,?)',
                        ('new-run', PLAN['successor'], self.origin, PLAN['call_id']))
        source = [{'type': 'tool_use', 'name': 'continue_subagent', 'id': PLAN['call_id'],
                   'input': {'child_id': PLAN['child'], 'after_run_id': PLAN['prior_run'],
                             'additional_turns': 1, 'instruction': PLAN['instruction']}}]
        tool = {'tool_use_id': PLAN['call_id'], 'is_error': False,
                'content': f'Child: {PLAN["child"]}\nRun: new-run\nCompleted: {PLAN["result"]}'}
        for mid, cid, typ, content, origin in (
                (self.origin, PLAN['successor'], 'agent', source, 'system_generated'),
                (self.answer, PLAN['successor'], 'tool', tool, 'system_generated'),
                ('sub-agent-continuation:new-run', PLAN['child'], 'user', {'text': PLAN['instruction']}, 'sub_agent_task')):
            self.db.execute('INSERT INTO messages VALUES (?,?,?,?,?)', (mid, cid, typ, json.dumps(content), origin))
        self.db.commit()

    def test_verifier_accepts_exact_routing_with_utf8_identity(self):
        # This only tests the verifier; these INSERTs are NEVER runtime evidence.
        self.assertEqual(probe.delivery(self.path, PLAN)['tool_result_message_id'], self.answer)

    def test_unaccepted_or_wrong_provenance_refused(self):
        for statement, reason in (
                ('UPDATE sub_agent_runs SET parent_accepted_at_unix_micros=NULL', 'accepted'),
                ("UPDATE conversations SET parent_conversation_id='foreign'", 'provenance'),
                ("UPDATE sub_agent_batches SET parent_conversation_id='foreign'", 'invoking')):
            with self.subTest(statement=statement):
                self.db.execute('SAVEPOINT test')
                self.db.execute(statement)
                self.db.execute('RELEASE test')
                self.db.commit()
                with self.assertRaisesRegex(RuntimeError, reason):
                    probe.delivery(self.path, PLAN)
                # Restore only verifier stand-in state, not any migration ledger.
                self.db.execute('UPDATE sub_agent_runs SET parent_accepted_at_unix_micros=123')
                self.db.execute('UPDATE conversations SET parent_conversation_id=?', (PLAN['spawning_parent'],))
                self.db.execute('UPDATE sub_agent_batches SET parent_conversation_id=?', (PLAN['successor'],))
                self.db.commit()

    def test_wrong_run_result_and_missing_invoking_message_refused(self):
        self.db.execute('UPDATE messages SET content=? WHERE message_id=?',
                        (json.dumps({'tool_use_id': PLAN['call_id'], 'is_error': False, 'content': PLAN['result']}), self.answer))
        self.db.commit()
        with self.assertRaisesRegex(RuntimeError, 'exact successful child/run'):
            probe.delivery(self.path, PLAN)
        self.db.execute('DELETE FROM messages WHERE message_id=?', (self.origin,))
        self.db.commit()
        with self.assertRaisesRegex(RuntimeError, 'invoking tool call'):
            probe.delivery(self.path, PLAN)

    def test_driver_labels_only_durable_acceptance_not_full_journey(self):
        # Orchestration-only mocks: no candidate or runtime evidence is produced.
        self.db.execute('CREATE TABLE _migrations(version INTEGER,name TEXT)')
        self.db.execute('DELETE FROM sub_agent_runs')
        self.db.commit()
        with patch.object(probe, 'disposable_fixture_guard') as guard, \
                patch.object(probe, 'process_check', return_value={'pid': 123}), \
                patch.object(probe, 'fixture_check'), patch.object(probe, 'build_opener') as opener, \
                patch.object(probe, 'delivery', return_value={'unit_test_only': True}):
            opener.return_value.open.return_value.__enter__.return_value.status = 200
            report = probe.drive(self.path, PLAN, 'http://127.0.0.1:1234', 123, {'ledger': []},
                                 data_dir=self.path.parent, receipt=self.path.parent / 'unit-receipt')
            guard.assert_called_once()
            self.assertEqual(report['component'], 'durable_db_acceptance')
            self.assertTrue(report['component_passed'])
            self.assertFalse(report['full_provider_journey_verified'])
            self.assertFalse(report['qualification']['successor_runtime_delivery'])

    def test_driver_reports_bounded_http_error_body_and_does_not_poll(self):
        self.db.execute('CREATE TABLE _migrations(version INTEGER,name TEXT)')
        self.db.execute('DELETE FROM sub_agent_runs')
        self.db.commit()
        for body, expected, truncated in (
                (b'{"error":"Model has no declared output-token maximum"}', 'output-token maximum', False),
                (b'x' * 4096 + b'NEVER-READ-TAIL', 'xxxx', True)):
            stream = BytesIO(body)
            error = probe.HTTPError('http://127.0.0.1:1234/chat', 400, 'Bad Request', {}, stream)
            with self.subTest(truncated=truncated), \
                    patch.object(probe, 'disposable_fixture_guard'), \
                    patch.object(probe, 'process_check'), patch.object(probe, 'fixture_check'), \
                    patch.object(probe, 'build_opener') as opener, patch.object(probe, 'delivery') as delivery:
                opener.return_value.open.side_effect = error
                with self.assertRaises(RuntimeError) as caught:
                    probe.drive(self.path, PLAN, 'http://127.0.0.1:1234', 123, {'ledger': []},
                                data_dir=self.path.parent, receipt=self.path.parent / 'unit-receipt')
                self.assertIn('HTTP 400', str(caught.exception))
                self.assertIn(expected, str(caught.exception))
                self.assertEqual('[truncated]' in str(caught.exception), truncated)
                self.assertNotIn('NEVER-READ-TAIL', str(caught.exception))
                self.assertLess(len(str(caught.exception)), 4200)
                self.assertTrue(stream.closed)
                delivery.assert_not_called()

    def test_duplicate_continuation_refused(self):
        self.db.execute('INSERT INTO sub_agent_runs SELECT * FROM sub_agent_runs')
        self.db.commit()
        with self.assertRaisesRegex(RuntimeError, 'exactly one'):
            probe.delivery(self.path, PLAN)


if __name__ == '__main__':
    unittest.main()
