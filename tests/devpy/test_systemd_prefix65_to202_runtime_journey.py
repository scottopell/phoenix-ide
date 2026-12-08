"""Offline orchestration tests: never launch a child process, server, VM or socket."""
import importlib.util
import json
from pathlib import Path
import sqlite3
import sys
import tempfile
import unittest
from contextlib import ExitStack, closing
from unittest.mock import Mock, patch

SCRIPTS = Path(__file__).resolve().parents[2] / 'docs/qa/systemd-prefix65-to202'


def load(name):
    spec = importlib.util.spec_from_file_location('journey_unit_' + name, SCRIPTS / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


with patch.dict(sys.modules, {'binding': load('binding')}):
    guest, probe = load('runtime_guest'), load('runtime_probe')
    with patch.dict(sys.modules, {'runtime_guest': guest, 'runtime_probe': probe}):
        journey = load('runtime_journey')


class JourneyTests(unittest.TestCase):
    def test_guard_precedes_all_effects(self):
        with patch.object(guest, 'guest_guard', side_effect=RuntimeError('not authorized')), \
                patch.object(guest, 'export_fixture') as export, \
                patch.object(journey.subprocess, 'Popen') as popen, \
                patch.object(journey.binding, 'load') as binding:
            with self.assertRaisesRegex(RuntimeError, 'not authorized'):
                journey.journey(None, None, None, None, None, None)
            export.assert_not_called()
            popen.assert_not_called()
            binding.assert_not_called()

    def test_environment_is_allowlisted_not_inherited(self):
        with patch.dict(journey.os.environ, {'OPENAI_API_KEY': 'real', 'HTTPS_PROXY': 'remote',
                                            'ANTHROPIC_BASE_URL': 'https://remote', 'LISTEN_FDS': '8'}):
            env = journey.environment(Path('/private'), 1234, 5678)
        self.assertEqual(set(env), {'PATH', 'HOME', 'XDG_CONFIG_HOME', 'XDG_DATA_HOME',
                                   'PHOENIX_DATA_DIR', 'PHOENIX_DB_PATH', 'PHOENIX_BIND_ADDR',
                                   'PHOENIX_PORT', 'PHOENIX_TLS', 'ANTHROPIC_API_KEY', 'ANTHROPIC_BASE_URL'})
        self.assertEqual(env['ANTHROPIC_BASE_URL'], 'http://127.0.0.1:1234/v1/messages')
        self.assertEqual(env['PHOENIX_BIND_ADDR'], '127.0.0.1')
        self.assertEqual(env['PHOENIX_TLS'], 'off')
        self.assertNotIn('real', env.values())

    def test_start_retains_private_streams_and_owned_pid(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(journey.subprocess, 'Popen') as popen:
            root = Path(tmp)
            children, evidence = [], {}
            child = journey.start(['/exact'], root, {'HOME': tmp}, 'test', children, evidence)
            self.assertEqual(children, [popen.return_value])
            self.assertIs(child, popen.return_value)
            self.assertEqual(evidence['processes'][0]['pid'], child.pid)
            for suffix in ('stdout', 'stderr'):
                self.assertEqual((root / ('test.' + suffix)).stat().st_mode & 0o777, 0o600)
            self.assertEqual(popen.call_args.kwargs['env'], {'HOME': tmp})
            self.assertEqual(popen.call_args.kwargs['stdin'], journey.subprocess.DEVNULL)

    def test_stop_never_force_kills_even_on_timeout(self):
        child = Mock()
        child.poll.return_value = None
        child.wait.side_effect = journey.subprocess.TimeoutExpired('owned', 15)
        with self.assertRaises(journey.subprocess.TimeoutExpired):
            journey.stop(child)
        child.terminate.assert_called_once_with()
        child.kill.assert_not_called()
        child.wait.assert_called_once_with(timeout=15)

    def test_bounded_wait_preserves_last_failure_and_checks_child_exit(self):
        child = Mock(pid=42, returncode=1)
        child.poll.return_value = None
        with patch.object(journey.time, 'monotonic', side_effect=[0, 0, 2]), \
                patch.object(journey.time, 'sleep'):
            with self.assertRaisesRegex(RuntimeError, 'not ready'):
                journey.wait_for(Mock(side_effect=RuntimeError('not ready')), [child], 1)
        child.poll.return_value = 1
        check = Mock()
        with self.assertRaisesRegex(RuntimeError, 'owned child 42 exited'):
            journey.wait_for(check, [child], 1)
        check.assert_not_called()

    def test_tcp_wait_connects_only_and_sends_no_requests(self):
        with patch.object(journey.socket, 'create_connection') as connect:
            self.assertTrue(journey.tcp_ready(1234))
            connect.assert_called_once_with(('127.0.0.1', 1234), timeout=0.2)
            connect.return_value.__enter__.return_value.send.assert_not_called()
            connect.return_value.__enter__.return_value.sendall.assert_not_called()

    def test_final_marker_agrees_with_exact_provider_script(self):
        script = probe.Script({'call_id': 'call', 'result': 'synthetic-result'})
        script.step = 2
        response = script.respond({'stream': True, 'model': 'claude-sonnet-4-6', 'messages': [
            {'role': 'user', 'content': [{'type': 'tool_result', 'tool_use_id': 'call',
                                        'content': 'synthetic-result'}]}]})
        self.assertIn(journey.FINAL_TEXT.encode(), response)

    def provider_inferences(self):
        return [{'step': n, 'request': {'model': 'claude-sonnet-4-6', 'stream': True},
                 'method': 'POST', 'path': '/v1/messages'} for n in (1, 2, 3)]

    def test_private_catalog_log_checks_discovery_and_inference_identity(self):
        plan = {'catalog': 'current-main'}
        inference = self.provider_inferences()
        for record in inference:
            record['request']['model'] = 'claude-sonnet-5-5'
        discovery = {'event': 'model_discovery', 'method': 'GET', 'path': '/v1/models',
                     'models': ['claude-sonnet-5-5']}
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / 'provider.jsonl'
            log.write_text(''.join(json.dumps(r) + '\n' for r in [discovery, *inference]))
            self.assertEqual(journey.provider_records(log, plan), inference)
            with self.assertRaises(RuntimeError):
                journey.provider_records(log)
            inference[0]['request']['model'] = 'claude-sonnet-4-6'
            log.write_text(''.join(json.dumps(r) + '\n' for r in [discovery, *inference]))
            with self.assertRaisesRegex(RuntimeError, 'model/stream'):
                journey.provider_records(log, plan)

    def test_provider_log_requires_exactly_three_successes(self):
        inference = self.provider_inferences()
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / 'provider.jsonl'
            for records in (inference[:1], inference + [inference[-1]],
                            list(reversed(inference))):
                log.write_text(''.join(json.dumps(row) + '\n' for row in records))
                with self.assertRaisesRegex(RuntimeError, 'three successful'):
                    journey.provider_records(log)
            log.write_text(''.join(json.dumps(row) + '\n' for row in inference))
            self.assertEqual(journey.provider_records(log), inference)

    def test_discovery_is_validated_but_not_counted_and_raw_log_is_preserved(self):
        discovery = {'event': 'model_discovery', 'method': 'GET', 'path': '/v1/models',
                     'models': ['claude-sonnet-4-6']}
        inference = self.provider_inferences()
        records = [discovery, inference[0], discovery, inference[1], inference[2], discovery]
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / 'provider.jsonl'
            raw = ''.join(json.dumps(row) + '\n' for row in records)
            log.write_text(raw)
            observed = journey.provider_records(log)
            self.assertEqual(observed, inference)
            self.assertEqual(log.read_text(), raw)
            with log.open('a') as output:
                output.write((json.dumps(discovery) + '\n') * 2)
            self.assertEqual(journey.provider_records(log), observed)
            self.assertEqual(log.read_text(), raw + (json.dumps(discovery) + '\n') * 2)

    def test_provider_log_rejects_errors_unknown_events_and_malformed_records(self):
        discovery = {'event': 'model_discovery', 'method': 'GET', 'path': '/v1/models',
                     'models': ['claude-sonnet-4-6']}
        inference = self.provider_inferences()
        invalid = [None, [], {'event': 'unknown'}, {'step': 1},
                   {**discovery, 'error': 'failed'}, {**discovery, 'step': 0},
                   {**discovery, 'request': {}}, {**discovery, 'method': 'POST'},
                   {**discovery, 'path': '/models'}, {**discovery, 'models': []},
                   {**inference[0], 'error': 'failed'}, {**inference[0], 'event': 'unknown'},
                   {**inference[0], 'method': 'GET'}, {**inference[0], 'path': '/wrong'},
                   {**inference[0], 'step': True}, {**inference[0], 'request': None}]
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / 'provider.jsonl'
            for record in invalid:
                with self.subTest(record=record):
                    records = [inference[0], record, *inference[1:]]
                    log.write_text(''.join(json.dumps(row) + '\n' for row in records))
                    with self.assertRaisesRegex(RuntimeError, 'provider record'):
                        journey.provider_records(log)

    def test_final_text_must_be_exact_durable_agent_text_and_idle(self):
        with tempfile.TemporaryDirectory() as tmp:
            database = Path(tmp) / 'standin.sqlite'
            with closing(sqlite3.connect(database)) as db, db:
                db.execute('CREATE TABLE conversations(id,state_kind,state)')
                db.execute('CREATE TABLE messages(message_id,conversation_id,message_type,content)')
                db.execute('INSERT INTO conversations VALUES(?,?,?)', ('s', 'idle', '{"type":"idle"}'))
                db.execute('INSERT INTO messages VALUES(?,?,?,?)',
                           ('final', 's', 'agent', json.dumps([{'type': 'text', 'text': journey.FINAL_TEXT}])))
            self.assertEqual(journey.final_state(database, {'successor': 's'})['final_message_id'], 'final')
            with closing(sqlite3.connect(database)) as db, db:
                db.execute("UPDATE conversations SET state_kind='awaiting_llm'")
            with self.assertRaisesRegex(RuntimeError, 'idle'):
                journey.final_state(database, {'successor': 's'})
            with closing(sqlite3.connect(database)) as db, db:
                db.execute("UPDATE conversations SET state_kind='idle'")
                db.execute('UPDATE messages SET content=?',
                           (json.dumps([{'type': 'text', 'text': journey.FINAL_TEXT + ' extra'}]),))
            with self.assertRaisesRegex(RuntimeError, 'exact provider final text'):
                journey.final_state(database, {'successor': 's'})

    def orchestrate(self, root, *, changed=False, drive_failure=False, early_failure=False,
                    cleanup_failure=False, evidence_failure=False):
        candidate, plan, binding = [root / name for name in ('candidate', 'plan', 'binding')]
        for path in (candidate, plan, binding):
            path.write_text('offline')
        candidate.chmod(0o700)
        data = root / 'fresh'
        order, owned = [], []
        before = {'ledger': [[201, 'old']], 'tables': {}}
        observed = {'delivery': {'run': {'run_id': 'run'}, 'batch': {'batch_id': 'batch'},
                                  'tool_result_message_id': 'result'}, 'final': {'final_message_id': 'final'}}

        def export(*args):
            order.append('seed')
            data.mkdir(mode=0o700)
            return {'synthetic_fixture': True}

        def start(argv, directory, env, label, children, evidence):
            order.append(label)
            child = Mock(pid=100 + len(owned), returncode=None)
            child.poll.return_value = None
            child.wait.return_value = 0
            children.append(child)
            owned.append(child)
            evidence.setdefault('processes', []).append({'pid': child.pid, 'argv': argv})
            return child

        with ExitStack() as stack:
            def mocked(obj, name, **kwargs):
                return stack.enter_context(patch.object(obj, name, **kwargs))
            mocked(guest, 'guest_guard')
            mocked(guest, 'export_fixture', side_effect=export)
            mocked(journey.binding, 'load', return_value={'asset_sha256': 'exact', 'ledger': [[201, 'old'], [202, 'new']]})
            mocked(journey.binding, 'digest', return_value='exact')
            mocked(probe, 'plan_load', return_value={'successor': 's'})
            snapshot = mocked(probe, 'snapshot', side_effect=lambda *a: order.append('snapshot201') or before)
            compare = mocked(probe, 'compare_migration', return_value={'ledger': '202', 'tables': {}},
                             side_effect=KeyError('early missing field') if early_failure else None)
            mocked(journey, 'start', side_effect=start)
            mocked(journey, 'tcp_ready', return_value=True)
            mocked(probe, 'process_check', side_effect=lambda pid, *a: {'pid': pid})
            drive = mocked(probe, 'drive', side_effect=RuntimeError('drive rejected') if drive_failure else None,
                           return_value={'component_passed': True})
            mocked(journey, 'completed', side_effect=[observed, {'changed': True}] if changed else None,
                   return_value=observed)
            mocked(journey.time, 'sleep')
            stop = mocked(journey, 'stop', side_effect=RuntimeError('cleanup rejected') if cleanup_failure else None)
            if evidence_failure:
                private_write = guest.private_write

                def write(path, payload):
                    if path.name == 'runtime-journey-evidence.json':
                        raise OSError('evidence write rejected')
                    return private_write(path, payload)

                mocked(guest, 'private_write', side_effect=write)
            if changed or drive_failure or early_failure:
                with self.assertRaises(RuntimeError) as caught:
                    journey.journey(root / 'source65', root / 'frozen', candidate, data, plan, binding,
                                    settle_seconds=0.001)
                expected = 'early missing field' if early_failure else ('changed' if changed else 'drive rejected')
                self.assertIn(expected, str(caught.exception.__cause__))
                self.assertIsInstance(caught.exception.__cause__, KeyError if early_failure else RuntimeError)
                self.assertIn(expected, str(caught.exception))
                if cleanup_failure:
                    self.assertIn('RuntimeError: cleanup rejected', str(caught.exception))
                if evidence_failure:
                    self.assertIn('OSError: evidence write rejected', str(caught.exception))
                    self.assertFalse((data / 'runtime-journey-evidence.json').exists())
                    for child in owned:
                        self.assertIn(unittest.mock.call(child), stop.call_args_list)
                    return
                evidence = json.loads((data / 'runtime-journey-evidence.json').read_text())
                self.assertFalse(evidence['component_passed'])
                self.assertIn(expected, evidence['errors'][0])
                for error in evidence['errors']:
                    self.assertIn(error, str(caught.exception))
                self.assertEqual(len(evidence['errors']), 1 + (len(owned) if cleanup_failure else 0))
            else:
                evidence = journey.journey(root / 'source65', root / 'frozen', candidate, data, plan, binding,
                                           settle_seconds=0.001)
                self.assertTrue(evidence['component_passed'])
                self.assertEqual(order[:4], ['seed', 'snapshot201', 'candidate-migrate-1', 'candidate-migrate-2'])
                self.assertEqual(compare.call_count, 2)
                snapshot.assert_called_once()
                self.assertEqual(drive.call_args.args[3], owned[3].pid)
                self.assertEqual(evidence['before_reopen'], evidence['after_reopen'])
                self.assertEqual(evidence['processes'][3]['argv'], evidence['processes'][4]['argv'])
            for child in owned:
                self.assertIn(unittest.mock.call(child), stop.call_args_list)
            self.assertTrue(all(value is False for value in evidence['qualification'].values()))
            self.assertEqual((data / 'runtime-journey-evidence.json').stat().st_mode & 0o777, 0o600)

    def test_component_orchestration_migrates_twice_reopens_and_remains_unqualified(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.orchestrate(Path(tmp).resolve())

    def test_reopen_identity_change_fails_and_cleans_all_owned_children(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.orchestrate(Path(tmp).resolve(), changed=True)

    def test_runtime_journey_does_not_require_exception_groups(self):
        self.assertNotIn('ExceptionGroup', (SCRIPTS / 'runtime_journey.py').read_text())

    def test_early_key_error_and_cleanup_errors_are_retained(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.orchestrate(Path(tmp).resolve(), early_failure=True, cleanup_failure=True)

    def test_evidence_write_failure_retains_original_and_cleanup_errors(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.orchestrate(Path(tmp).resolve(), early_failure=True, cleanup_failure=True,
                             evidence_failure=True)

    def test_drive_error_is_retained_not_hidden_by_cleanup(self):
        with tempfile.TemporaryDirectory() as tmp:
            self.orchestrate(Path(tmp).resolve(), drive_failure=True)


if __name__ == '__main__':
    unittest.main()
