"""Local control-plane tests; these do NOT claim guest/systemd lifecycle coverage.

No VM, server, fake systemctl, fabricated ledger, or migration runs here. Real
lifecycle evidence is produced only by guest_lifecycle.py's persistent report.

These are historical 65-to-201 contracts, not current production admission.
The unchanged guest recipe still needs the historical helper staged as its
helper input for a historical-only rerun; it cannot qualify a newer candidate.
"""
import atexit
import ast
import importlib.util
import os
from pathlib import Path
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
HARNESS = ROOT / 'docs/qa/systemd-prefix65-to201/guest_lifecycle.py'
HISTORICAL_HELPER_REF = '7b4329de18bc24f3c6e7ae85be500b5681adb7b9:scripts/systemd_deploy_helper.py'


def materialize_historical_helper(destination):
    # Disable partial-clone lazy fetching: missing local history must fail closed.
    source = subprocess.run(
        ['git', '-C', str(ROOT), 'show', HISTORICAL_HELPER_REF],
        check=True, capture_output=True,
        env={**os.environ, 'GIT_NO_LAZY_FETCH': '1'},
    ).stdout
    destination.write_bytes(source)
    return destination


_helper_directory = tempfile.TemporaryDirectory(prefix='prefix65-historical-helper-')
atexit.register(_helper_directory.cleanup)
HELPER = materialize_historical_helper(Path(_helper_directory.name) / 'systemd_deploy_helper.py')


def load(name, path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    sys.modules[name] = module
    spec.loader.exec_module(module)
    return module


qa = load('prefix65_lifecycle_unit_test', HARNESS)


class TestInputBindingTests(unittest.TestCase):
    def test_missing_historical_object_fails_without_materializing_a_helper(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory) / 'helper.py'
            failure = subprocess.CalledProcessError(128, ['git', 'show'])
            with mock.patch.object(subprocess, 'run', side_effect=failure) as read_object:
                with self.assertRaises(subprocess.CalledProcessError):
                    materialize_historical_helper(destination)
            self.assertFalse(destination.exists())
            self.assertEqual(read_object.call_args.args[0],
                             ['git', '-C', str(ROOT), 'show', HISTORICAL_HELPER_REF])
            self.assertEqual(read_object.call_args.kwargs['env']['GIT_NO_LAZY_FETCH'], '1')
            self.assertTrue(read_object.call_args.kwargs['check'])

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

    def test_materialized_cli_helper_rebinds_only_two_constants_and_is_hash_bound(self):
        with tempfile.TemporaryDirectory() as directory:
            source = Path(directory) / 'production-helper.py'
            destination = Path(directory) / 'retained-test-helper.py'
            source.write_bytes(HELPER.read_bytes())
            before = source.read_bytes()
            provenance = qa.materialize_test_helper(source, destination)
            self.assertEqual(source.read_bytes(), before)
            self.assertEqual(provenance['source_sha256'], qa.sha256(source))
            self.assertEqual(provenance['test_copy_sha256'], qa.sha256(destination))
            self.assertEqual(provenance['scope'], 'TEST ONLY; materialized helper copy; no production admission')
            source_lines = before.decode().splitlines()
            copy_lines = destination.read_text().splitlines()
            self.assertEqual(sum(left != right for left, right in zip(source_lines, copy_lines)), 2)
            self.assertEqual(provenance['rebound_constants'], [
                'PUBLISHED_SCHEMA65_TO201_COMMIT', 'PUBLISHED_SCHEMA65_TO201_ASSET_SHA256'])
            test_helper = load('prefix65_materialized_cli_test', destination)
            self.assertEqual(test_helper.PUBLISHED_SCHEMA65_TO201_COMMIT, qa.CANDIDATE_COMMIT)
            self.assertEqual(test_helper.PUBLISHED_SCHEMA65_TO201_ASSET_SHA256, qa.CANDIDATE_HASH)
            self.assertEqual(test_helper.PUBLISHED_SCHEMA65_TO201_REGISTRY_SHA256,
                             '2ba4569ccc530a2f610e28f2299c182779287fbfaee1c2f77193db2bc2ba3cf0')

    def test_retained_cli_recovery_runs_a_fresh_helper_process(self):
        with tempfile.TemporaryDirectory() as directory:
            retained = Path(directory) / 'helper.py'
            retained.write_text('# test helper copy')
            state = {'helper': str(retained), 'helper_sha256': qa.sha256(retained),
                     'retained_helper': str(retained), 'manifest': str(Path(directory) / 'manifest.json'), 'test_helper_provenance': {'scope': 'TEST ONLY'}}
            helper = SimpleNamespace()
            completed = SimpleNamespace(returncode=0, stdout='committed\n', stderr='')
            with mock.patch.object(qa.subprocess, 'run', return_value=completed) as run_cli, \
                    mock.patch.object(qa, 'save'):
                self.assertEqual(qa.run_retained_helper_cli(helper, state), 'committed')
            self.assertEqual(run_cli.call_args.args[0], [
                sys.executable, str(retained), 'recover-current', '--manifest', str(Path(directory) / 'manifest.json')])
            self.assertEqual(run_cli.call_args.kwargs, {'capture_output': True, 'text': True, 'timeout': 900})
            self.assertEqual(state['recovery_cli']['helper_sha256'], qa.sha256(retained))
            self.assertEqual(state['recovery_cli']['scope'], 'TEST ONLY')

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


class PostmarkerFaultTests(unittest.TestCase):
    """Exercise fail-closed fault selection only; no guest lifecycle is simulated."""
    def test_fault_cases_are_separate_and_postmarker_only(self):
        self.assertEqual(qa.POSTMARKER_FAULTS, {
            'postmarker-helper-tamper': 'helper',
            'postmarker-config-tamper': 'config',
            'postmarker-lsof-unavailable': 'lsof',
        })
        self.assertTrue(set(qa.POSTMARKER_FAULTS).issubset(qa.CASES))
        self.assertEqual(qa.CASES[:3], ('cutover', 'premarker', 'postmarker'))
        self.assertEqual(qa.CASES[3:5], ('postmarker-cli-recovery', 'migration68-repair-replay'))
        self.assertEqual(qa.PARTIAL_PREFIX_CASES, {'migration68-repair-replay'})
        self.assertEqual(qa.CLI_RECOVERY_CASES,
                         {'postmarker-cli-recovery', 'migration68-repair-replay'})

    def test_fault_injection_changes_only_the_selected_retained_input(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            helper_copy = root / 'retained-helper.py'
            environment = root / 'phoenix.env'
            binary = root / 'phoenix'
            helper_copy.write_bytes(b'retained helper')
            environment.write_bytes(b'PHOENIX_TLS=off\\n')
            binary.write_bytes(b'candidate')
            manifest = SimpleNamespace(
                controller_helper=SimpleNamespace(path=str(helper_copy), sha256=qa.sha256(helper_copy)),
                targets=SimpleNamespace(environment=str(environment), binary=str(binary)))
            helper = SimpleNamespace()
            state = {'case': 'postmarker-helper-tamper'}
            before_env, before_binary = environment.read_bytes(), binary.read_bytes()
            changed = qa.inject_postmarker_fault(helper, state, manifest)
            self.assertEqual(changed['kind'], 'helper')
            self.assertNotEqual(changed['before_sha256'], changed['after_sha256'])
            self.assertEqual(environment.read_bytes(), before_env)
            self.assertEqual(binary.read_bytes(), before_binary)

            state['case'] = 'postmarker-config-tamper'
            before_helper, before_binary = helper_copy.read_bytes(), binary.read_bytes()
            changed = qa.inject_postmarker_fault(helper, state, manifest)
            self.assertEqual(changed['kind'], 'config')
            self.assertNotEqual(changed['before_sha256'], changed['after_sha256'])
            self.assertEqual(helper_copy.read_bytes(), before_helper)
            self.assertEqual(binary.read_bytes(), before_binary)

    def test_unusable_actual_resolved_lsof_isolated_to_its_mode(self):
        with tempfile.TemporaryDirectory() as directory:
            executable = Path(directory) / 'real-resolved-lsof'
            executable.write_bytes(b'lsof executable')
            executable.chmod(0o750)
            manifest = SimpleNamespace()
            state = {'case': 'postmarker-lsof-unavailable'}
            with mock.patch.object(qa.shutil, 'which', side_effect=[str(executable), None]):
                changed = qa.inject_postmarker_fault(SimpleNamespace(), state, manifest)
            self.assertEqual(changed['path'], str(executable.resolve()))
            self.assertEqual(changed['before_mode'], 0o750)
            self.assertEqual(changed['after_mode'], 0o640)
            self.assertEqual(changed['before_sha256'], changed['after_sha256'])
            self.assertEqual(executable.read_bytes(), b'lsof executable')
            self.assertFalse(executable.stat().st_mode & 0o111)

    def test_retained_recovery_inputs_reject_every_missing_mandatory_file(self):
        names = ('migration_started', 'source.sqlite', 'source-proof.json',
                 'rehearsal.sqlite', 'rehearsal-proof.json')
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = SimpleNamespace(candidate=SimpleNamespace(binary=SimpleNamespace(path=str(root / 'candidate'))))
            for name in names:
                (root / name).write_text(name)
            self.assertEqual(set(qa.retained_recovery_inputs(None, manifest)), set(names))
            for name in names:
                with self.subTest(name=name):
                    (root / name).unlink()
                    with self.assertRaises(FileNotFoundError):
                        qa.retained_recovery_inputs(None, manifest)
                    (root / name).write_text(name)

    def test_chmod_fault_reaches_real_unavailable_dependency_diagnostic(self):
        helper = load('prefix65_real_dependency_probe_test', HELPER)
        with tempfile.TemporaryDirectory() as directory:
            executable = Path(directory) / 'lsof'
            executable.write_text('not executed')
            executable.chmod(0o755)
            with mock.patch.dict('os.environ', {'PATH': directory}):
                qa.inject_postmarker_fault(helper, {'case': 'postmarker-lsof-unavailable'}, None)
                with self.assertRaisesRegex(helper.ValidationError, 'required lsof executable is unavailable') as caught:
                    helper.preflight_executable('lsof', '-v', expected='lsof')
                qa.require_refusal_diagnostic('lsof', str(caught.exception))

    def test_each_recovery_refusal_requires_its_exact_fault_diagnostic(self):
        diagnostics = {
            'helper': 'controller helper checksum mismatch',
            'config': 'protected installed configuration drift',
            'lsof': 'required lsof executable is unavailable',
        }
        for kind, diagnostic in diagnostics.items():
            with self.subTest(kind=kind):
                qa.require_refusal_diagnostic(kind, diagnostic)
                with self.assertRaisesRegex(RuntimeError, 'diagnostic mismatch'):
                    qa.require_refusal_diagnostic(kind, 'some other current_forward_failed reason')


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
