"""Local control-plane tests; these do NOT claim guest/systemd lifecycle coverage.

No VM, server, fake systemctl, fabricated ledger, or migration runs here. Real
lifecycle evidence is produced only by guest_lifecycle.py's persistent report.
"""
import ast
import importlib.util
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
HARNESS = ROOT / 'docs/qa/systemd-prefix65-to201/guest_lifecycle.py'
HELPER = ROOT / 'scripts/systemd_deploy_helper.py'


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


qa = load('prefix65_lifecycle_unit_test', HARNESS)


class TestInputBindingTests(unittest.TestCase):
    def test_import_has_no_host_or_guest_side_effects(self):
        with mock.patch('subprocess.run', side_effect=AssertionError('subprocess at import')), \
                mock.patch.object(Path, 'mkdir', side_effect=AssertionError('mkdir at import')), \
                mock.patch.object(Path, 'write_text', side_effect=AssertionError('write at import')):
            load('prefix65_lifecycle_inert_import_test', HARNESS)

    def test_private_binding_changes_only_two_identity_constants(self):
        production = load('prefix65_production_admission_test', HELPER)
        scoped = load('prefix65_scoped_admission_test', HELPER)
        before = dict(scoped.__dict__)
        source = HELPER.read_bytes()
        qa.bind_test_input(scoped)
        changed = {key for key in before if before[key] != scoped.__dict__[key]}
        self.assertEqual(changed, {'PUBLISHED_SCHEMA65_TO201_COMMIT', 'PUBLISHED_SCHEMA65_TO201_ASSET_SHA256'})
        self.assertEqual(scoped.PUBLISHED_SCHEMA65_TO201_COMMIT, qa.CANDIDATE_COMMIT)
        self.assertEqual(scoped.PUBLISHED_SCHEMA65_TO201_ASSET_SHA256, qa.CANDIDATE_HASH)
        self.assertEqual(scoped.PUBLISHED_SCHEMA65_TO201_REGISTRY_SHA256, qa.REGISTRY_HASH)
        self.assertEqual(production.PUBLISHED_SCHEMA65_TO201_COMMIT, '0518de34141f3e7184c96f896b36eca8670a3eab')
        self.assertEqual(production.PUBLISHED_SCHEMA65_TO201_ASSET_SHA256,
                         'fe72904d95bbf61514070355b450a7b352708a4acd7897a8dea9ab989f8f39fc')
        self.assertEqual(HELPER.read_bytes(), source)
        for name in ('Systemctl', 'activate', 'stage_handoff', 'recover_current_path', 'validate_manifest',
                     'source_prefix', 'candidate_registry', 'run_current_migration'):
            self.assertIs(scoped.__dict__[name], before[name])

    def test_exact_pinned_payload_matches_retained_baseline_manifest(self):
        import json
        path = HARNESS.parent / 'receipts/baseline-2da55e5c/candidate-build-manifest.json'
        record = json.loads(path.read_text())
        self.assertEqual(record['source_sha'], qa.CANDIDATE_COMMIT)
        self.assertEqual(record['sha256']['phoenix_ide-x86_64-unknown-linux-musl'], qa.CANDIDATE_HASH)
        self.assertIs(record['source_clean'], True)
        self.assertEqual(record['target'], 'x86_64-unknown-linux-musl')

    def test_wrong_candidate_fails_before_any_binary_or_systemctl_execution(self):
        helper = load('prefix65_wrong_input_test', HELPER)
        with tempfile.TemporaryDirectory() as directory:
            inputs = Path(directory)
            (inputs / 'candidate-binary').write_bytes(b'not the pinned PR payload')
            with mock.patch.object(qa, 'secure'), \
                    mock.patch.object(helper, 'installed_runtime_identity', side_effect=AssertionError('executed wrong binary')), \
                    mock.patch('subprocess.run', side_effect=AssertionError('executed command')):
                with self.assertRaisesRegex(RuntimeError, 'wrong pinned TEST INPUT: candidate-binary'):
                    qa.validate_inputs(helper, inputs)

    def test_harness_and_helper_parse_as_python310(self):
        for path in (HARNESS, HELPER):
            with self.subTest(path=path):
                ast.parse(path.read_text(), feature_version=(3, 10))


class BoundaryWrapperTests(unittest.TestCase):
    """Test ordering adapter only, not a replacement lifecycle implementation."""
    def test_real_return_value_and_arguments_precede_checkpoint(self):
        calls = []
        marker = object()
        def operation(*args, **kwargs):
            calls.append(('real', args, kwargs))
            return marker
        target = SimpleNamespace(operation=operation)
        original = qa.wrap_after_real(target, 'operation', lambda first: calls.append(('checkpoint', first)))
        self.assertIs(original, operation)
        self.assertIs(target.operation('manifest', 'prepared', flag=True), marker)
        self.assertEqual(calls, [('real', ('manifest', 'prepared'), {'flag': True}), ('checkpoint', 'manifest')])

    def test_failed_real_method_never_checkpoints(self):
        checkpoint = mock.Mock()
        def operation(*args):
            raise ValueError('real method failed')
        target = SimpleNamespace(operation=operation)
        qa.wrap_after_real(target, 'operation', checkpoint)
        with self.assertRaisesRegex(ValueError, 'real method failed'):
            target.operation('manifest')
        checkpoint.assert_not_called()

    def test_wrapper_does_not_swallow_checkpoint_control_transfer(self):
        class StopAtCheckpoint(BaseException):
            pass
        def stop(first):
            raise StopAtCheckpoint()
        target = SimpleNamespace(operation=lambda value: value)
        qa.wrap_after_real(target, 'operation', stop)
        with self.assertRaises(StopAtCheckpoint):
            target.operation('manifest')


class RecoveryGateTests(unittest.TestCase):
    def setUp(self):
        self.helper = load('prefix65_recovery_gate_test', HELPER)
        self.state = {'checkpoint_boot_id': 'boot-before', 'manifest': '/unused/manifest.json', 'case': 'postmarker'}

    def test_same_boot_refused_before_inspecting_or_recovering(self):
        with mock.patch.object(qa, 'boot_id', return_value='boot-before'), \
                mock.patch.object(qa, 'assert_fenced', side_effect=AssertionError('fence inspection reached')), \
                mock.patch.object(self.helper, 'recover_current_path', side_effect=AssertionError('recovery reached')):
            with self.assertRaisesRegex(RuntimeError, 'actual guest reboot did not occur'):
                qa.resume_recovery(self.helper, self.state, object())

    def test_postmarker_loss_refused_before_systemctl_or_recovery(self):
        # Real marker reader against an empty temporary directory, not a fake ledger.
        with tempfile.TemporaryDirectory() as directory:
            self.state['manifest'] = str(Path(directory) / 'manifest.json')
            with mock.patch.object(qa, 'boot_id', return_value='boot-after'), \
                    mock.patch.object(qa, 'assert_fenced', side_effect=AssertionError('fence inspection reached')), \
                    mock.patch.object(self.helper, 'recover_current_path', side_effect=AssertionError('recovery reached')):
                with self.assertRaisesRegex(RuntimeError, 'marker changed across reboot'):
                    qa.resume_recovery(self.helper, self.state, object())

    def test_premarker_new_marker_refused_before_systemctl_or_recovery(self):
        with tempfile.TemporaryDirectory() as directory:
            self.state.update(case='premarker', manifest=str(Path(directory) / 'manifest.json'))
            (Path(directory) / 'migration_started').write_text('unexpected marker')
            with mock.patch.object(qa, 'boot_id', return_value='boot-after'), \
                    mock.patch.object(qa, 'assert_fenced', side_effect=AssertionError('fence inspection reached')), \
                    mock.patch.object(self.helper, 'recover_current_path', side_effect=AssertionError('recovery reached')):
                with self.assertRaisesRegex(RuntimeError, 'marker changed across reboot'):
                    qa.resume_recovery(self.helper, self.state, object())

    def test_non_linux_cannot_reach_guest_commands(self):
        with mock.patch.object(sys, 'platform', 'darwin'), \
                mock.patch('subprocess.run', side_effect=AssertionError('command on host')):
            with self.assertRaisesRegex(RuntimeError, 'Linux guest root required'):
                qa.guest_guard()

    def test_symlink_input_is_not_canonical(self):
        with tempfile.TemporaryDirectory() as directory:
            original = Path(directory) / 'original'
            original.write_text('source')
            link = Path(directory) / 'link'
            link.symlink_to(original)
            with self.assertRaisesRegex(RuntimeError, 'noncanonical path'):
                qa.secure(link)


if __name__ == '__main__':
    unittest.main()
