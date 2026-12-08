"""Follow-up protocol/guard regressions, not shipped-binary acceptance."""
import importlib.util
import json
from pathlib import Path
import socket
import sys
import tarfile
import tempfile
import threading
import unittest
from unittest import mock
from urllib.request import Request, urlopen

ROOT = Path(__file__).resolve().parents[2]
HERE = ROOT / 'docs/qa/systemd-prefix65-to202'
sys.path.insert(0, str(HERE))
spec = importlib.util.spec_from_file_location('runtime_followup', HERE / 'runtime_followup.py')
followup = importlib.util.module_from_spec(spec)
spec.loader.exec_module(followup)


class FollowupTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.plan = followup.probe.plan_load(HERE / 'runtime-plan.json')

    def request(self, step, mode='restart'):
        p = self.plan
        if step == 1:
            content, tools = p['kickoff'], ['continue_subagent']
        elif step == 2 and mode == 'restart':
            content, tools = p['instruction'], ['submit_result']
        else:
            text = 'Sub-agent interrupted by server restart' if mode == 'restart' else 'Sub-agent is not available to this parent'
            content = [{'type': 'tool_result', 'tool_use_id': p['call_id'], 'is_error': mode != 'restart', 'content': text}]
            tools = ['continue_subagent']
        return {'model': 'claude-sonnet-4-6', 'stream': True,
                'messages': [{'role': 'user', 'content': content}],
                'tools': [{'name': t} for t in tools]}

    def provider(self, mode):
        return followup.FollowupProvider(self.plan, mode, self.root / 'provider.jsonl')

    def test_refusal_requires_exact_native_error_result_and_no_third_request(self):
        p = self.provider('foreign')
        self.assertEqual(p.choose(self.request(1))['name'], 'continue_subagent')
        bad = self.request(2, 'foreign')
        bad['messages'][-1]['content'][0]['is_error'] = False
        with self.assertRaisesRegex(RuntimeError, 'refusal'):
            p.choose(bad)
        with self.assertRaisesRegex(RuntimeError, 'extra'):
            p.choose(self.request(3, 'foreign'))

    def test_refusal_rejects_unrelated_tool_failure(self):
        p = self.provider('scope')
        p.choose(self.request(1))
        request = self.request(2, 'scope')
        request['messages'][-1]['content'][0]['content'] = 'Model unavailable'
        with self.assertRaisesRegex(RuntimeError, 'native child-access'):
            p.choose(request)

    def test_barrier_is_real_child_request_and_yields_no_response(self):
        p = self.provider('restart')
        p.choose(self.request(1))
        result = []
        thread = threading.Thread(target=lambda: result.append(p.choose(self.request(2))))
        thread.start()
        self.assertTrue(p.arrived.wait(2))
        self.assertTrue(thread.is_alive())
        self.assertFalse(p.abort.is_set())
        self.assertEqual(result, [])
        p.abort.set()
        thread.join(2)
        self.assertEqual(result, [None])
        self.assertEqual(p.choose(self.request(3))['type'], 'text')
        events = [json.loads(line) for line in p.log.read_text().splitlines()]
        self.assertEqual([e['step'] for e in events if e['event'] == 'inference'], [1, 2, 3])

    def test_barrier_rejects_parent_instead_of_child_request(self):
        p = self.provider('restart')
        p.choose(self.request(1))
        with self.assertRaisesRegex(RuntimeError, 'not child'):
            p.choose(self.request(1))
        self.assertFalse(p.arrived.is_set())

    def test_actual_http_discovery_and_first_sse(self):
        p = self.provider('archive')
        with socket.socket() as sock:
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
        server, thread = followup.provider_server(p, port)
        try:
            with urlopen(f'http://127.0.0.1:{port}/v1/models') as response:
                self.assertEqual(json.load(response)['data'][0]['id'], 'claude-sonnet-4-6')
            req = Request(f'http://127.0.0.1:{port}/v1/messages',
                          data=json.dumps(self.request(1)).encode(), headers={'Content-Type': 'application/json'})
            with urlopen(req) as response:
                self.assertEqual(response.status, 200)
                self.assertIn(b'continue_subagent', response.read())
            self.assertIsNone(p.failed)
        finally:
            server.shutdown()
            server.server_close()
            thread.join(2)

    def test_prestart_variants_use_real_retained_schema_and_remove_access(self):
        import sqlite3
        archive = HERE / 'receipts/runtime-44648f334/cutover/runtime-evidence.tar.gz'
        with tarfile.open(archive) as tar:
            for name in ('runtime.sqlite', 'runtime.sqlite-wal', 'runtime.sqlite-shm'):
                member = tar.getmember(name)
                self.assertTrue(member.isfile())
                self.assertLess(member.size, 16 * 1024 * 1024)
                (self.root / name).write_bytes(tar.extractfile(member).read())
        src = sqlite3.connect(f'file:{self.root / "runtime.sqlite"}?mode=ro', uri=True)
        try:
            for mode in ('foreign', 'scope', 'archive'):
                path = self.root / (mode + '.sqlite')
                out = sqlite3.connect(path)
                src.backup(out)
                out.close()
                plan = dict(self.plan)
                followup.setup_variant(path, plan, mode)
                with sqlite3.connect(path) as db:
                    self.assertEqual(db.execute('PRAGMA foreign_key_check').fetchall(), [])
                    self.assertEqual(db.execute('SELECT COUNT(*) FROM sub_agent_continuation_parents WHERE parent_conversation_id=? AND child_conversation_id=?',
                                                (plan['successor'], plan['child'])).fetchone()[0], 0)
        finally:
            src.close()

    def test_wrong_candidate_rejected_before_export_or_runtime(self):
        args = ['runtime_followup.py', '--source65', 'unused', '--frozen201', 'unused',
                '--candidate', sys.executable, '--data-dir', str(self.root / 'unused'),
                '--plan', str(HERE / 'runtime-plan.json'), '--binding', str(HERE / 'release-binding.json')]
        with mock.patch.object(sys, 'argv', args), mock.patch.object(followup.guest, 'guest_guard'), \
                mock.patch.object(followup.guest, 'export_fixture') as export:
            with self.assertRaisesRegex(RuntimeError, 'exact RC39'):
                followup.direct_main()
            export.assert_not_called()
            self.assertFalse((self.root / 'unused').exists())


if __name__ == '__main__':
    unittest.main()
