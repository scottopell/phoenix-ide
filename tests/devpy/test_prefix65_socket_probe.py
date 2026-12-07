from __future__ import annotations

from contextlib import ExitStack
import importlib.util
import json
from pathlib import Path
import socket
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import MagicMock, patch


MODULE_PATH = (Path(__file__).resolve().parents[2]
               / 'docs/qa/systemd-prefix65-to201/guest_socket_probe.py')
SPEC = importlib.util.spec_from_file_location('guest_socket_probe', MODULE_PATH)
probe = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(probe)


class FakeControl:
    service = 'phoenix-ide.service'
    socket = 'phoenix-ide.socket'

    def verify_protected_configuration(self):
        pass

    def assert_inactive(self):
        pass

    def inspect(self):
        return SimpleNamespace(service_active=False, socket_active=False, main_pid=0)


class FakeHelper:
    Systemctl = staticmethod(lambda manifest: FakeControl())

    @staticmethod
    def verify_start_inhibit_files(manifest):
        pass


class SocketProbeTests(TestCase):
    def test_structured_conditions_need_not_render_unit_assignment(self):
        responses = [
            SimpleNamespace(returncode=0, stderr='', stdout='ConditionResult=no\nConditionTimestampMonotonic=123\nConditions=[unprintable]\n'),
            SimpleNamespace(returncode=0, stderr='', stdout='[Unit]\nConditionPathExists=!/\n'),
        ]
        with patch.object(probe.subprocess, 'run', side_effect=responses):
            snapshot = probe._condition_snapshot('phoenix-ide.service')
        self.assertEqual(snapshot['condition_timestamp_monotonic'], 123)
        self.assertEqual(snapshot['conditions'], '[unprintable]')
        self.assertEqual(snapshot['inhibit_condition'], 'ConditionPathExists=!/')

    def test_reads_configured_loopback_tcp_listener(self):
        path = Path(self.id().replace('.', '_'))
        try:
            path.write_text('[Socket]\nListenStream=127.0.0.1:18031\nNoDelay=true\n')
            self.assertEqual(probe._listener(path), ('127.0.0.1', 18031))
        finally:
            path.unlink(missing_ok=True)

    def test_rejects_multiple_or_non_loopback_listener(self):
        path = Path(self.id().replace('.', '_'))
        try:
            for content in (
                '[Socket]\nListenStream=127.0.0.1:80\nListenStream=127.0.0.1:81\n',
                '[Socket]\nListenStream=192.0.2.1:80\n',
            ):
                path.write_text(content)
                with self.assertRaises(probe.SocketProbeError):
                    probe._listener(path)
        finally:
            path.unlink(missing_ok=True)

    def test_tcp_attempts_are_bounded_and_capture_connection_refusal(self):
        listener = socket.socket()
        listener.bind(('127.0.0.1', 0))
        port = listener.getsockname()[1]
        listener.close()
        result = probe._traffic('127.0.0.1', port, attempts=2)
        self.assertEqual(len(result), 2)
        self.assertTrue(all(not row['connected'] and row['errno'] is not None for row in result))

    def test_payload_sent_only_after_connection_returns_and_records_established(self):
        events = []
        connection = MagicMock()
        connection.__enter__.return_value = connection

        def connect(*args, **kwargs):
            events.append('connected')
            return connection

        def send(payload):
            self.assertEqual(events, ['connected'])
            self.assertEqual(payload, b'QA')
            events.append('sent')

        connection.sendall.side_effect = send
        with (patch.object(probe.socket, 'create_connection', side_effect=connect),
              patch.object(probe.time, 'sleep')):
            result = probe._traffic('127.0.0.1', 1234, attempts=1, payload=b'QA')
        self.assertEqual(events, ['connected', 'sent'])
        self.assertEqual(result, [{'connected': True, 'send': {'sent': True}}])

    def test_send_reset_does_not_erase_established_connection(self):
        connection = MagicMock()
        connection.sendall.side_effect = ConnectionResetError(104, 'reset')
        with (patch.object(probe.socket, 'create_connection', return_value=connection),
              patch.object(probe.time, 'sleep')):
            result = probe._traffic('127.0.0.1', 1234, attempts=1, payload=b'QA')
        self.assertEqual(len(result), 1)
        self.assertTrue(result[0]['connected'])
        self.assertEqual(result[0]['send']['sent'], False)
        self.assertEqual(result[0]['send']['errno'], 104)

    def test_no_payload_does_not_send(self):
        connection = MagicMock()
        with (patch.object(probe.socket, 'create_connection', return_value=connection),
              patch.object(probe.time, 'sleep')):
            self.assertEqual(probe._traffic('127.0.0.1', 1234, attempts=1),
                             [{'connected': True}])
        connection.sendall.assert_not_called()

    def test_failed_connect_has_no_send_outcome(self):
        with (patch.object(probe.socket, 'create_connection',
                           side_effect=ConnectionRefusedError(111, 'refused')),
              patch.object(probe.time, 'sleep')):
            result = probe._traffic('127.0.0.1', 1234, attempts=1, payload=b'QA')
        self.assertFalse(result[0]['connected'])
        self.assertEqual(result[0]['errno'], 111)
        self.assertNotIn('send', result[0])

    def _dependency_mocks(self, run):
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(patch.object(probe.subprocess, 'run', side_effect=run))
        write = stack.enter_context(patch.object(probe.Path, 'write_text'))
        unlink = stack.enter_context(patch.object(probe.Path, 'unlink'))
        listener = MagicMock()
        listener.getsockname.return_value = ('127.0.0.1', 1234)
        stack.enter_context(patch.object(probe.socket, 'socket', return_value=listener))
        before = {'condition_timestamp_monotonic': 100}
        stack.enter_context(patch.object(probe, '_condition_snapshot', return_value=before))
        return stack, write, unlink, before

    def test_dependency_unit_defers_activation_and_flushes_pending(self):
        response = SimpleNamespace(returncode=0, stdout='', stderr='')
        stack, write, unlink, before = self._dependency_mocks(lambda *a, **kw: response)
        traffic = stack.enter_context(patch.object(probe, '_traffic', return_value=[{'connected': True}]))
        stack.enter_context(patch.object(probe, '_wait_for_fresh_failed_condition', return_value={}))
        probe._dependency_trigger(FakeHelper, SimpleNamespace())
        content = write.call_args.args[0]
        self.assertIn('FlushPending=yes\nDeferAcceptSec=30s\n', content)
        self.assertIn('Service=phoenix-ide.service\n', content)
        self.assertTrue(traffic.call_args.kwargs['payload'].startswith(b'prefix65 QA'))
        unlink.assert_called_once_with(missing_ok=True)

    def test_failure_diagnostics_are_captured_before_stop(self):
        commands = []

        def run(args, **kwargs):
            commands.append(args)
            return SimpleNamespace(returncode=0, stdout='status evidence', stderr='')

        stack, write, unlink, before = self._dependency_mocks(run)
        stack.enter_context(patch.object(probe, '_traffic', return_value=[{'connected': False}]))
        with self.assertRaises(probe.SocketProbeError) as caught:
            probe._dependency_trigger(FakeHelper, SimpleNamespace())
        diagnostic = json.loads(str(caught.exception).split('; diagnostics=', 1)[1])
        self.assertEqual(diagnostic['port'], 1234)
        self.assertEqual(diagnostic['condition_before'], before)
        self.assertEqual(diagnostic['condition_current'], before)
        self.assertEqual(diagnostic['start_result']['returncode'], 0)
        self.assertEqual(diagnostic['outcomes'], [{'connected': False}])
        name = diagnostic['socket']
        show = next(i for i, args in enumerate(commands) if args[:2] == ['systemctl', 'show'])
        journal = next(i for i, args in enumerate(commands) if args[0] == 'journalctl')
        stop = commands.index(['systemctl', 'stop', name])
        self.assertLess(show, stop)
        self.assertLess(journal, stop)
        for prop in ('Result', 'ActiveState', 'SubState', 'FlushPending', 'Triggers',
                     'DeferAcceptUSec', 'Listen', 'TriggerLimitIntervalUSec', 'TriggerLimitBurst'):
            self.assertIn('--property=' + prop, commands[show])
        self.assertEqual({arg for arg in commands[journal] if arg.startswith('--unit=')},
                         {'--unit=' + name, '--unit=phoenix-ide.service', '--unit=phoenix-ide.socket'})
        self.assertIn('--lines=80', commands[journal])
        self.assertIn('--since=-2min', commands[journal])
        self.assertIn('--boot=0', commands[journal])
        self.assertIn('--output=short-precise', commands[journal])
        unlink.assert_called_once()

    def test_current_condition_diagnostic_failure_is_recorded(self):
        response = SimpleNamespace(returncode=0, stdout='', stderr='')
        stack, write, unlink, before = self._dependency_mocks(lambda *a, **kw: response)
        stack.enter_context(patch.object(probe, '_condition_snapshot', side_effect=[
            before, probe.SocketProbeError('condition inspection failed')]))
        stack.enter_context(patch.object(probe, '_traffic', return_value=[{'connected': False}]))
        with self.assertRaisesRegex(probe.SocketProbeError, 'did not accept') as caught:
            probe._dependency_trigger(FakeHelper, SimpleNamespace())
        diagnostic = json.loads(str(caught.exception).split('; diagnostics=', 1)[1])
        self.assertEqual(diagnostic['condition_current'], {'error': 'condition inspection failed'})
        self.assertIn('socket_status', diagnostic)
        self.assertIn('journal', diagnostic)
        unlink.assert_called_once()

    def test_trigger_failure_retains_secondary_cleanup_state_failure(self):
        response = SimpleNamespace(returncode=0, stdout='', stderr='')
        stack, write, unlink, before = self._dependency_mocks(lambda *a, **kw: response)
        stack.enter_context(patch.object(probe, '_traffic', return_value=[{'connected': False}]))
        stack.enter_context(patch.object(probe, '_state', side_effect=RuntimeError('cleanup state failed')))
        with self.assertRaisesRegex(probe.SocketProbeError, 'did not accept') as caught:
            probe._dependency_trigger(FakeHelper, SimpleNamespace())
        self.assertEqual(caught.exception.__notes__,
                         ["cleanup_error=RuntimeError('cleanup state failed')"])
        unlink.assert_called_once()

    def test_successful_trigger_still_raises_cleanup_state_failure(self):
        response = SimpleNamespace(returncode=0, stdout='', stderr='')
        stack, write, unlink, before = self._dependency_mocks(lambda *a, **kw: response)
        stack.enter_context(patch.object(probe, '_traffic', return_value=[{'connected': True}]))
        stack.enter_context(patch.object(probe, '_wait_for_fresh_failed_condition', return_value={}))
        state = stack.enter_context(patch.object(probe, '_state', side_effect=[
            FakeControl(), RuntimeError('cleanup state failed')]))
        with self.assertRaisesRegex(RuntimeError, 'cleanup state failed'):
            probe._dependency_trigger(FakeHelper, SimpleNamespace())
        self.assertEqual(state.call_count, 2)
        unlink.assert_called_once()

    def test_diagnostic_commands_bound_failures_and_output(self):
        with patch.object(probe.subprocess, 'run', side_effect=TimeoutError('timed out')) as run:
            self.assertEqual(probe._diagnostic_command(['systemctl', 'show']),
                             {'error': 'timed out'})
        self.assertEqual(run.call_args.kwargs['timeout'], 5)
        response = SimpleNamespace(returncode=1, stdout='x' * 14000, stderr='y' * 4000)
        with patch.object(probe.subprocess, 'run', return_value=response):
            result = probe._diagnostic_command(['systemctl', 'show'])
        self.assertEqual(len(result['stdout']), 12000)
        self.assertEqual(len(result['stderr']), 2000)

    def test_diagnostic_error_does_not_mask_failure_or_skip_cleanup(self):
        response = SimpleNamespace(returncode=0, stdout='', stderr='')
        stack, write, unlink, before = self._dependency_mocks(lambda *a, **kw: response)
        stack.enter_context(patch.object(probe, '_traffic', return_value=[{'connected': False}]))
        stack.enter_context(patch.object(probe, '_trigger_diagnostics', side_effect=RuntimeError('diagnostic failed')))
        with self.assertRaisesRegex(probe.SocketProbeError, 'did not accept.*diagnostic failed'):
            probe._dependency_trigger(FakeHelper, SimpleNamespace())
        unlink.assert_called_once()

    def test_traffic_probe_reports_limited_claim_and_checks_stopped_state(self):
        manifest = SimpleNamespace(targets=SimpleNamespace(socket='/unused'))
        with (patch.object(probe, '_listener', return_value=('127.0.0.1', 18031)),
              patch.object(probe, '_traffic', return_value=[{'connected': False, 'errno': 111}]) as traffic,
              patch.object(probe, '_dependency_trigger', return_value={'claim': 'controlled'})):
            result = probe.probe_fenced_socket_traffic(FakeHelper, manifest)
        self.assertEqual(traffic.call_count, 1)
        self.assertIn('not itself an activation attempt', result['production_listener']['claim'])
        self.assertEqual(result['unit_state'], {'service_active': False, 'socket_active': False, 'main_pid': 0})
        self.assertEqual(result['controlled_dependency_activation']['claim'], 'controlled')

    def test_fresh_failed_condition_event_proves_activation_was_processed(self):
        before = {
            'condition_result': 'yes',
            'condition_timestamp_monotonic': 100,
            'conditions': '[unprintable]', 'inhibit_condition': 'ConditionPathExists=!/',
        }
        after = {
            'condition_result': 'no',
            'condition_timestamp_monotonic': 101,
            'conditions': '[unprintable]', 'inhibit_condition': 'ConditionPathExists=!/',
        }
        with patch.object(probe, '_condition_snapshot', return_value=after):
            observed = probe._wait_for_fresh_failed_condition('phoenix.service', before)
        self.assertEqual(observed, after)

    def test_missing_causal_condition_event_times_out_closed(self):
        before = {
            'condition_result': 'yes',
            'condition_timestamp_monotonic': 100,
            'conditions': '[unprintable]', 'inhibit_condition': 'ConditionPathExists=!/',
        }
        unchanged = dict(before)
        with (patch.object(probe, '_condition_snapshot', return_value=unchanged),
              patch.object(probe.time, 'monotonic', side_effect=[0.0, 2.0]),
              patch.object(probe.time, 'sleep')):
            with self.assertRaisesRegex(probe.SocketProbeError, 'timed out.*before=.*after='):
                probe._wait_for_fresh_failed_condition('phoenix.service', before, timeout=1.0)

    def test_production_listener_acceptance_fails_closed(self):
        manifest = SimpleNamespace(targets=SimpleNamespace(socket='/unused'))
        with (patch.object(probe, '_listener', return_value=('127.0.0.1', 18031)),
              patch.object(probe, '_traffic', return_value=[{'connected': True}]),
              patch.object(probe, '_dependency_trigger') as trigger):
            with self.assertRaisesRegex(probe.SocketProbeError, 'unexpectedly accepted'):
                probe.probe_fenced_socket_traffic(FakeHelper, manifest)
            trigger.assert_not_called()


if __name__ == '__main__':
    import unittest
    unittest.main()
