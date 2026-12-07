from __future__ import annotations

import importlib.util
from pathlib import Path
import socket
from types import SimpleNamespace
from unittest import TestCase
from unittest.mock import patch


MODULE_PATH = (Path(__file__).resolve().parents[2]
               / 'docs/qa/systemd-prefix65-to201/guest_socket_probe.py')
SPEC = importlib.util.spec_from_file_location('guest_socket_probe', MODULE_PATH)
probe = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(probe)


class FakeControl:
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
