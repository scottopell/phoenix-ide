"""Offline adapter tests. Synthetic identities below are never release bindings."""
from contextlib import closing
import copy
import base64
import hashlib
import io
import pathlib
import tarfile
import importlib.util
import json
from pathlib import Path
import subprocess
import sqlite3
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / 'docs/qa/systemd-prefix65-to202'


def load(name):
    spec = importlib.util.spec_from_file_location('target202_test_' + name, SCRIPTS / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


binding = load('binding')
# Keep the generic import name local to module loading; don't pollute other tests.
with patch.dict(sys.modules, {'binding': binding}):
    guest = load('guest_lifecycle')
    transport = load('transport')
    prepare = load('prepare')


def synthetic_binding():
    return dict(format='phoenix-published-schema65-to202-v1', git_sha='a' * 40,
                version='0.0.0-test', release_tag='v0.0.0-test', asset_name=binding.ASSET,
                asset_sha256='b' * 64, registry_sha256='c' * 64,
                ledger=[[v, 'synthetic-' + str(v)] for v in binding.VERSIONS[:-1]]
                       + [[202, 'subagent_successor_parent_access']],
                verification={'evidence': ['synthetic offline test only']})


class BindingTests(unittest.TestCase):
    def read(self, data):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'binding.json'
            path.write_text(json.dumps(data))
            return binding.load(path)

    def test_missing_binding_fails_closed(self):
        with tempfile.TemporaryDirectory() as directory:
            with self.assertRaisesRegex(RuntimeError, 'verified checked-in'):
                binding.load(Path(directory) / 'absent.json')

    def test_complete_synthetic_binding(self):
        data = synthetic_binding()
        self.assertEqual(self.read(data), data)

    def test_hashes_interval_evidence_and_tag_required(self):
        changes = [('git_sha', 'short'), ('asset_sha256', ''), ('registry_sha256', 'unknown'),
                   ('release_tag', 'vwrong'), ('ledger', [[202, 'subagent_successor_parent_access']]),
                   ('verification', {})]
        for key, value in changes:
            with self.subTest(key=key):
                data = synthetic_binding()
                data[key] = value
                with self.assertRaises(RuntimeError):
                    self.read(data)

    def test_helper_contract_checked_without_rebinding(self):
        data = synthetic_binding()
        helper = SimpleNamespace(PUBLISHED_SCHEMA65_TO202_MODE=binding.MODE,
            PUBLISHED_SCHEMA65_TO202_TAG=data['release_tag'],
            PUBLISHED_SCHEMA65_TO202_COMMIT=data['git_sha'],
            PUBLISHED_SCHEMA65_TO202_VERSION=data['version'],
            PUBLISHED_SCHEMA65_TO202_REGISTRY_SHA256=data['registry_sha256'],
            PUBLISHED_SCHEMA65_TO202_ASSET_SHA256=data['asset_sha256'],
            PUBLISHED_SCHEMA65_TO201_COMMIT='historical must not change')
        before = copy.deepcopy(vars(helper))
        binding.verify_helper(helper, data)
        self.assertEqual(vars(helper), before)
        helper.PUBLISHED_SCHEMA65_TO202_COMMIT = 'd' * 40
        with self.assertRaisesRegex(RuntimeError, 'COMMIT'):
            binding.verify_helper(helper, data)

    def test_registry_hash_and_names_both_checked(self):
        data = synthetic_binding()
        source = 'const MIGRATIONS: &[Migration] = &[\n' + ''.join(
            f'Migration {{ version: {v}, name: "{n}" }},\n' for v, n in data['ledger']) + '\n];'
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / 'migrations.rs'
            path.write_text(source)
            data['registry_sha256'] = binding.digest(path)
            self.assertEqual(binding.registry(path, data), data['ledger'])
            data['ledger'][0][1] = 'different-name'
            with self.assertRaisesRegex(RuntimeError, 'differs'):
                binding.registry(path, data)
            path.write_text(source + 'drift')
            with self.assertRaisesRegex(RuntimeError, 'hash mismatch'):
                binding.registry(path, data)


class HostSourceClosureTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.expected = {}
        for name in transport.RECIPE_FILES:
            staged = self.path / name
            staged.parent.mkdir(parents=True, exist_ok=True)
            staged.write_bytes(('synthetic staged source: ' + name).encode())
            self.expected[name] = binding.digest(staged)
        (self.path / 'payload.sha256').write_text(''.join(
            f'{digest}  ./{name}\n' for name, digest in self.expected.items()))
        self.report = {'release_binding_sha256': self.expected['release-binding.json'],
                       'published_recipe_sha256': dict(self.expected)}
        rendered = transport.render(synthetic_binding())
        start = rendered.index('# BEGIN published source closure verification\n')
        end = rendered.index('# END published source closure verification\n', start)
        self.check = rendered[start:end]

    def verify(self):
        exec(self.check, {'path': self.path, 'report': self.report})

    def test_accepts_only_exact_staged_payload_closure(self):
        self.verify()

    def test_wrong_but_present_release_binding_hash_refused(self):
        self.report['release_binding_sha256'] = 'f' * 64
        with self.assertRaisesRegex(AssertionError, 'binding digest differs'):
            self.verify()

    def test_each_wrong_but_present_recipe_hash_refused(self):
        for name in self.expected:
            with self.subTest(name=name):
                self.report['published_recipe_sha256'] = dict(self.expected, **{name: 'f' * 64})
                with self.assertRaisesRegex(AssertionError, 'recipe closure differs'):
                    self.verify()

    def test_missing_extra_and_nonmapping_recipe_receipts_refused(self):
        missing = dict(self.expected)
        missing.pop('fixture65.py')
        for value in (missing, dict(self.expected, unexpected='f' * 64), 'present but invalid'):
            with self.subTest(value=value):
                self.report['published_recipe_sha256'] = value
                with self.assertRaisesRegex(AssertionError, 'recipe closure differs'):
                    self.verify()

    def test_consistently_forged_guest_hashes_still_refused(self):
        # Guest-reported binding and mapping agree with each other, not the payload.
        self.report['release_binding_sha256'] = 'f' * 64
        self.report['published_recipe_sha256']['release-binding.json'] = 'f' * 64
        with self.assertRaisesRegex(AssertionError, 'binding digest differs'):
            self.verify()

    def test_missing_staged_entry_and_duplicate_staged_entries_refused(self):
        receipt = self.path / 'payload.sha256'
        lines = receipt.read_text().splitlines(keepends=True)
        receipt.write_text(''.join(lines[1:]))
        with self.assertRaises(KeyError):
            self.verify()
        receipt.write_text(''.join(lines + lines[:1]))
        with self.assertRaisesRegex(AssertionError, 'duplicate staged payload'):
            self.verify()


class RuntimeArchiveTests(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.addCleanup(self.directory.cleanup)
        self.path = Path(self.directory.name)
        self.component = {'component_passed': True, 'scope': 'synthetic component only'}
        self.report = {'runtime_component': self.component}
        rendered = transport.render(synthetic_binding())
        start = rendered.index('# BEGIN runtime archive verification\n')
        end = rendered.index('# END runtime archive verification\n', start)
        self.check = rendered[start:end]

    def frame(self, members=None):
        buffer = io.BytesIO()
        if members is None:
            members = [('runtime-journey-evidence.json', json.dumps(self.component).encode())]
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            for name, value in members:
                member = tarfile.TarInfo(name)
                if value is None:
                    member.type = tarfile.SYMTYPE
                    member.linkname = '/outside'
                    archive.addfile(member)
                else:
                    member.size = len(value)
                    archive.addfile(member, io.BytesIO(value))
        payload = buffer.getvalue()
        return 'PHOENIX_RUNTIME_ARCHIVE=' + hashlib.sha256(payload).hexdigest() + ':' + base64.b64encode(payload).decode()

    def verify(self, lines, case='cutover', report=None):
        exec(self.check, {'lines': lines, 'case': case, 'path': self.path,
                         'report': self.report if report is None else report,
                         'json': json, 'pathlib': pathlib})

    def test_archive_digest_and_component_are_bound_without_extraction(self):
        frame = self.frame()
        self.verify([frame])
        archive = self.path / 'runtime-evidence.tar.gz'
        self.assertEqual(binding.digest(archive), self.report['runtime_archive_sha256'])
        self.assertFalse((self.path / 'runtime-journey-evidence.json').exists())

    def test_cutover_requires_exactly_one_archive_other_cases_require_none(self):
        frame = self.frame()
        legacy = guest.configure(synthetic_binding())
        for case in legacy.CASES:
            with self.subTest(case=case):
                if case == 'cutover':
                    for lines in ([], [frame, frame]):
                        with self.assertRaisesRegex(AssertionError, 'evidence frame'):
                            self.verify(lines)
                else:
                    self.verify([], case, {})
                    with self.assertRaisesRegex(AssertionError, 'evidence frame'):
                        self.verify([frame], case, {})
                    with self.assertRaisesRegex(AssertionError, 'unexpected runtime component'):
                        self.verify([], case)

    def test_tampered_digest_missing_component_and_report_mismatch_refused(self):
        frame = self.frame()
        forged = 'PHOENIX_RUNTIME_ARCHIVE=' + '0' * 64 + ':' + frame.split(':', 1)[1]
        for lines, message in (([forged], 'digest mismatch'),
                               ([self.frame([])], 'missing or failed'),
                               ([self.frame([('runtime-journey-evidence.json', b'{"component_passed": false}')])], 'missing or failed')):
            with self.subTest(message=message):
                with self.assertRaisesRegex(AssertionError, message):
                    self.verify(lines)
        with self.assertRaisesRegex(AssertionError, 'differs from report'):
            self.verify([frame], report={'runtime_component': dict(self.component, extra=True)})
        self.assertFalse((self.path / 'runtime-evidence.tar.gz').exists())

    def test_unsafe_duplicate_and_oversized_members_refused(self):
        for members, message in (([('../outside', b'')], 'unsafe'),
                                 ([('/outside', b'')], 'unsafe'),
                                 ([('link', None)], 'member type'),
                                 ([('same', b''), ('same', b'')], 'duplicate'),
                                 ([('runtime-journey-evidence.json', b' ' * (1024 * 1024 + 1))], 'invalid runtime component')):
            with self.subTest(message=message):
                with self.assertRaisesRegex(AssertionError, message):
                    self.verify([self.frame(members)])
        self.assertFalse((self.path / 'outside').exists())
        with self.assertRaisesRegex(AssertionError, 'encoded size exceeds'):
            self.verify(['PHOENIX_RUNTIME_ARCHIVE=' + '0' * 64 + ':' + 'A' * (4 * ((16 * 1024 * 1024 + 2) // 3) + 1)])


class FinishWrapperTests(unittest.TestCase):
    def test_real_configured_finish_loads_journey_and_keeps_qualification_false(self):
        legacy = guest.module('offline_finish_legacy', guest.historical('guest_lifecycle.py'))
        terminal = Mock(return_value='offline terminal finish')
        legacy.finish = terminal
        component = {'component_passed': True, 'scope': 'synthetic component only'}
        journey = SimpleNamespace(journey=Mock(return_value=component))
        with tempfile.TemporaryDirectory() as directory:
            inputs = Path(directory)
            (inputs / 'frozen201-binary').write_bytes(b'synthetic frozen exporter')
            (inputs / 'frozen201-provenance.json').write_text(json.dumps(
                {'binary_sha256': binding.digest(inputs / 'frozen201-binary')}))
            helper_path = inputs / 'helper.py'
            helper_path.write_bytes(b'synthetic production helper')
            manifest = SimpleNamespace(controller_helper=SimpleNamespace(path=helper_path))
            with patch.object(guest, 'module', side_effect=[legacy, journey]) as loader:
                configured = guest.configure(synthetic_binding())
                state = {'case': 'cutover', 'inputs': str(inputs)}
                with patch.object(Path, 'mkdir') as mkdir, patch.object(sys, 'path', list(sys.path)):
                    self.assertEqual(configured.finish(None, state, manifest, 'committed'),
                                     'offline terminal finish')
                mkdir.assert_called_once_with(mode=0o700, exist_ok=False)
                runtime = inputs / 'runtime-source/docs/qa/systemd-prefix65-to202'
                self.assertEqual(loader.call_args.args,
                                 ('published202_runtime_journey', runtime / 'runtime_journey.py'))
                journey.journey.assert_called_once_with(inputs / 'schema65.sqlite',
                    inputs / 'frozen201-binary', inputs / 'candidate-binary', legacy.ROOT / 'runtime',
                    runtime / 'runtime-plan.json', runtime / 'release-binding.json')
                terminal.assert_called_once_with(None, state, manifest, 'committed')
                self.assertIs(state['runtime_component'], component)
                self.assertFalse(state['qualification']['successor_runtime_delivery'])
            journey.journey.reset_mock()
            for case in legacy.CASES:
                if case == 'cutover':
                    continue
                state = {'case': case, 'helper_sha256': binding.digest(helper_path)}
                configured.finish(None, state, manifest, 'offline-result')
                self.assertNotIn('runtime_component', state)
                self.assertFalse(state['qualification']['successor_runtime_delivery'])
            journey.journey.assert_not_called()


class ReuseTests(unittest.TestCase):
    def test_manifest_adapter_reads202_only_without_helper_mutation(self):
        helper = SimpleNamespace(PUBLISHED_SCHEMA65_TO202_MODE=binding.MODE,
                                 PUBLISHED_SCHEMA65_TO202_TAG='vsynthetic',
                                 PUBLISHED_SCHEMA65_TO201_MODE='old-mode', other=17)
        before = dict(vars(helper))
        adapter = guest.ManifestInputs(helper)
        self.assertEqual(adapter.PUBLISHED_SCHEMA65_TO201_MODE, binding.MODE)
        self.assertEqual(adapter.PUBLISHED_SCHEMA65_TO201_TAG, 'vsynthetic')
        self.assertEqual(adapter.other, 17)
        self.assertEqual(vars(helper), before)

    def test_all_eight_cases_and_real_recovery_are_reused(self):
        legacy = guest.configure(synthetic_binding())
        self.assertEqual(len(legacy.CASES), 8)
        self.assertEqual(legacy.resume_recovery.__module__, 'published202_historical_lifecycle')
        self.assertEqual(legacy.assert_fenced.__module__, 'published202_historical_lifecycle')
        self.assertEqual(legacy.checkpoint.__module__, 'published202_historical_lifecycle')
        with self.assertRaisesRegex(RuntimeError, 'rebinding forbidden'):
            legacy.materialize_test_helper(None, None)
        with self.assertRaisesRegex(RuntimeError, 'contract is missing'):
            legacy.bind_test_input(SimpleNamespace())

    def test_transport_render_is_shell_valid_and_preserves_isolation(self):
        rendered = transport.render(synthetic_binding())
        historical = (transport.HISTORICAL / 'kvm_lifecycle_probe.sh').read_text()
        result = subprocess.run(['bash', '-n'], input=rendered, text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        start = '    qemu-system-x86_64 -machine q35,accel=kvm'
        end = '  qemu_pid=$!'
        self.assertEqual(rendered[rendered.index(start):rendered.index(end)],
                         historical[historical.index(start):historical.index(end)])
        self.assertIn('-nic none', rendered)
        self.assertIn('historical_guest_lifecycle.py', rendered)
        self.assertNotIn('raw.replace(before, after', rendered)
        self.assertNotIn('47840947541', rendered)
        self.assertNotIn('test_copy_expected_sha256', rendered)
        self.assertIn('range(1, 203)', rendered)
        self.assertIn("cli.get('helper_sha256') == source_helper_sha256", rendered)

    def test_runtime_stages_historical_semantic_receipt(self):
        receipt = 'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-semantic-report.txt'
        self.assertIn(receipt, transport.RUNTIME_FILES)
        self.assertTrue((ROOT / receipt).is_file())
        self.assertIn('runtime-source/' + receipt, transport.RECIPE_FILES)
        rendered = transport.render(synthetic_binding())
        self.assertIn('"$payload/runtime-source/' + receipt + '"', rendered)

    def test_transport_drift_is_a_hard_failure(self):
        with self.assertRaisesRegex(RuntimeError, 'anchor drift'):
            transport.replace_once('same same', 'same', 'new')
        with self.assertRaisesRegex(RuntimeError, 'order drift'):
            transport.section('end begin', 'begin', 'end', '')

    def test_prepare_checks_actual_bytes_and_exports_full202_metadata(self):
        data = synthetic_binding()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            candidate, inputs, payload, evidence = [root / name for name in
                                                     ('candidate', 'inputs', 'payload', 'evidence')]
            for path in (candidate, inputs, payload, evidence):
                path.mkdir()
            binary = candidate / binding.ASSET
            binary.write_bytes(b'non-executable synthetic candidate; never run')
            data['asset_sha256'] = binding.digest(binary)
            registry = candidate / 'migrations.rs'
            registry.write_text('const MIGRATIONS: &[Migration] = &[\n' + ''.join(
                f'Migration {{ version: {v}, name: "{n}" }},\n' for v, n in data['ledger']) + '\n];')
            data['registry_sha256'] = binding.digest(registry)
            database = inputs / 'schema65.sqlite'
            with closing(sqlite3.connect(database)) as db, db:
                db.execute('CREATE TABLE _migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL)')
                db.executemany('INSERT INTO _migrations VALUES (?, ?)', data['ledger'][:65])
            exported = dict(format='phoenix-prefix65-guest-input-v1', synthetic_fixture=True,
                            database=dict(file='schema65.sqlite', sha256=binding.digest(database),
                                ledger=[dict(version=v, name=n) for v, n in data['ledger'][:65]]))
            (inputs / 'manifest.json').write_text(json.dumps(exported))
            bound = root / 'release-binding.json'
            bound.write_text(json.dumps(data))
            with patch.object(binding, 'BINDING', bound):
                prepare.prepare(candidate, inputs, payload, evidence)
                metadata = json.loads((payload / 'candidate-metadata.json').read_text())
                self.assertEqual(metadata['ledger'], data['ledger'])
                self.assertEqual(metadata['identity']['git_sha'], data['git_sha'])
                self.assertEqual((payload / 'migrations.rs').read_bytes(), registry.read_bytes())
                binary.write_bytes(b'tampered synthetic candidate')
                with self.assertRaisesRegex(RuntimeError, 'not the verified published asset'):
                    prepare.prepare(candidate, inputs, payload, evidence)

    def test_prepare_refuses_unbound_before_touching_payload(self):
        with patch.object(binding, 'load', side_effect=RuntimeError('unbound')):
            with self.assertRaisesRegex(RuntimeError, 'unbound'):
                prepare.prepare(Path('/absent'), Path('/absent'), Path('/absent'), Path('/absent'))


if __name__ == '__main__':
    unittest.main()
