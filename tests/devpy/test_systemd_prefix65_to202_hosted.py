"""Offline orchestration tests. No download, candidate, provider or VM execution."""
import copy
import base64
from contextlib import closing
import sqlite3
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import types
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
HERE = ROOT / 'docs/qa/systemd-prefix65-to202'


def load(name):
    spec = importlib.util.spec_from_file_location('hosted202_test_' + name, HERE / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


binding = load('binding')
with patch.dict(sys.modules, {'binding': binding}):
    transport = load('transport')
    with patch.dict(sys.modules, {'transport': transport}):
        hosted = load('hosted')


def data():
    return dict(format='phoenix-published-schema65-to202-v1', git_sha=hosted.SOURCE,
                version='0.13.2-rc.39', release_tag=hosted.TAG, asset_name=binding.ASSET,
                asset_sha256='a' * 64, registry_sha256='b' * 64,
                ledger=[[v, 'synthetic-' + str(v)] for v in binding.VERSIONS[:-1]]
                + [[202, 'subagent_successor_parent_access']],
                verification={'evidence': ['offline synthetic test only'],
                              'asset_sha256': {name: 'a' * 64 for name in hosted.ASSETS}})


class HostedTests(unittest.TestCase):
    def test_pins_and_exact_source_required(self):
        valid = data()
        with patch.object(binding, 'load', return_value=valid):
            self.assertEqual(hosted.checked_binding(), valid)
        for key, value in [('git_sha', 'c' * 40), ('release_tag', 'vwrong')]:
            invalid = dict(valid, **{key: value})
            with patch.object(binding, 'load', return_value=invalid), self.assertRaises(RuntimeError):
                hosted.checked_binding()
        for invalid in ({}, {binding.ASSET: 'a' * 64}, dict(valid['verification']['asset_sha256'], SHA256SUMS='bad')):
            changed = copy.deepcopy(valid)
            changed['verification']['asset_sha256'] = invalid
            with patch.object(binding, 'load', return_value=changed), self.assertRaises(RuntimeError):
                hosted.checked_binding()

    def test_no_local_admission(self):
        with patch.dict(os.environ, {}, clear=True), patch.object(hosted, 'run') as execute:
            with self.assertRaisesRegex(RuntimeError, 'hosted Linux'):
                hosted.admission()
            execute.assert_not_called()

    def test_shell_preserves_qemu_and_eight_cases(self):
        original = transport.render(data())
        rendered = hosted.render(data())
        before = original[original.index('    qemu-system-x86_64'):original.index('  qemu_pid=$!')]
        self.assertIn(before, rendered)
        self.assertIn('-cpu qemu64', before)
        self.assertIn('-nic none', before)
        self.assertNotIn('virtfs', before)
        self.assertIn('for case_name in ' + ' '.join(hosted.CASES) + '; do', rendered)
        self.assertIn(hosted.CPU_EXPORT, rendered)
        self.assertNotIn('runtime_probe.py', rendered)
        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory) / 'transport.sh'
            script.write_text(rendered)
            subprocess.run(['bash', '-n', str(script)], check=True, capture_output=True)

    def test_cpu_export_syntax_and_fail_closed(self):
        code = hosted.CPU_EXPORT.split("<<'CPU202'\n", 1)[1].rsplit('\nCPU202', 1)[0]
        compile(code, '<CPU202>', 'exec')
        self.assertIn("{'avx', 'avx2', 'bmi1', 'bmi2'}", code)
        self.assertIn("hashlib.sha256(binary.read_bytes())", code)
        self.assertIn("identity.get('git_sha')", code)

    def test_export_fixture_captures_wal_rows_and_hash_survives_source_close(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source, target = root / 'source.sqlite', root / 'schema65.sqlite'
            ledger = [(1, 'first'), (65, 'last')]
            with closing(sqlite3.connect(source)) as writer:
                writer.execute('PRAGMA journal_mode=WAL')
                writer.execute('PRAGMA wal_autocheckpoint=0')
                writer.execute('CREATE TABLE _migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL)')
                writer.executemany('INSERT INTO _migrations VALUES (?, ?)', ledger)
                writer.execute('CREATE TABLE populated (id INTEGER PRIMARY KEY, value TEXT NOT NULL)')
                writer.execute("INSERT INTO populated VALUES (1, 'committed in WAL')")
                writer.commit()
                self.assertGreater(Path(str(source) + '-wal').stat().st_size, 0)
                before_close = binding.digest(source)
                # An immutable reader sees only the main file, not the committed WAL pages.
                with closing(sqlite3.connect(source.as_uri() + '?immutable=1', uri=True)) as main_only:
                    self.assertEqual(main_only.execute("SELECT name FROM sqlite_master").fetchall(), [])
                digest = hosted.export_fixture(source, target, ledger)
                with closing(sqlite3.connect(target)) as exported:
                    self.assertEqual(exported.execute('SELECT * FROM populated').fetchall(),
                                     [(1, 'committed in WAL')])
                    self.assertEqual(exported.execute('PRAGMA journal_mode').fetchone(), ('delete',))
                    self.assertEqual(exported.execute('PRAGMA integrity_check').fetchall(), [('ok',)])
                    self.assertEqual(exported.execute('PRAGMA foreign_key_check').fetchall(), [])
                self.assertEqual(binding.digest(target), digest)
            self.assertNotEqual(binding.digest(source), before_close)
            self.assertEqual(binding.digest(target), digest)
            self.assertEqual(target.stat().st_mode & 0o777, 0o600)
            self.assertFalse(Path(str(target) + '-wal').exists())
            self.assertFalse(Path(str(target) + '-shm').exists())

    def test_export_fixture_rejects_wrong_ledger_and_foreign_key_violations(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            source = root / 'source.sqlite'
            with closing(sqlite3.connect(source)) as writer:
                writer.executescript('CREATE TABLE _migrations (version INTEGER, name TEXT);'
                                     "INSERT INTO _migrations VALUES (65, 'last');"
                                     'CREATE TABLE parent (id INTEGER PRIMARY KEY);'
                                     'CREATE TABLE child (parent_id INTEGER REFERENCES parent(id));'
                                     'INSERT INTO child VALUES (99);')
            with patch.object(binding, 'digest') as digest:
                with self.assertRaisesRegex(RuntimeError, 'ledger disagreement'):
                    hosted.export_fixture(source, root / 'wrong-ledger.sqlite', [(65, 'wrong')])
                with self.assertRaisesRegex(RuntimeError, 'foreign_key_check failed'):
                    hosted.export_fixture(source, root / 'invalid-fk.sqlite', [(65, 'last')])
                digest.assert_not_called()

    def test_fixture_subprocess_failure_survives_temporary_cleanup(self):
        for stage in ('historical_identity', 'historical_migration'):
            with self.subTest(stage=stage), tempfile.TemporaryDirectory() as directory:
                destination = Path(directory) / 'uploaded-input'
                transient_roots = []
                output, stderr = b'failure stdout\xff\n', b'failure stderr\xfe\n'
                def fetch(tag, asset, target, digest, size):
                    transient_roots.append(target.parent)
                    target.mkdir()
                    (target / asset).write_bytes(b'historical fixture generator')
                    return {}
                def identity(binary, env, expected):
                    if stage == 'historical_identity':
                        raise subprocess.CalledProcessError(23, [str(binary), '--build-identity'], output, stderr)
                    return '{}'
                def migrate(command, **kwargs):
                    raise subprocess.CalledProcessError(31, command, output, stderr)
                fake = types.SimpleNamespace(
                    OLD_TAG='test-only-predecessor', LINUX_ASSET='historical-binary',
                    OLD_LINUX_SHA256='a' * 64, OLD_LINUX_SIZE=1, OLD_IDENTITY={}, OLD_COMMIT='old',
                    fetch_asset=fetch, isolated_env=lambda *args: {}, assert_identity=identity,
                    registry=lambda *args: (data()['ledger'][:65], 'b' * 64), run=migrate)
                with patch.object(hosted, 'admission', return_value=data()), patch.dict(sys.modules, {'rehearse': fake}), patch.object(sys, 'path', sys.path.copy()):
                    with self.assertRaises(subprocess.CalledProcessError) as failure:
                        hosted.fixtures(destination)
                self.assertFalse(transient_roots[0].exists())
                receipt_path = destination / 'fixture-preparation.json'
                self.assertEqual(receipt_path.stat().st_mode & 0o777, 0o600)
                receipt = json.loads(receipt_path.read_text())
                self.assertEqual(receipt['stage'], stage)
                self.assertEqual(receipt['status'], 'failed')
                self.assertEqual(receipt['command'], failure.exception.cmd)
                self.assertEqual(receipt['returncode'], failure.exception.returncode)
                self.assertEqual(base64.b64decode(receipt['stdout_base64']), output)
                self.assertEqual(base64.b64decode(receipt['stderr_base64']), stderr)
                self.assertIn('failure stdout', receipt['stdout'])
                self.assertIn('failure stderr', receipt['stderr'])

    def test_fixture_subprocess_text_output_and_success(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            self.assertEqual(hosted.fixture_subprocess(root, 'identity', lambda: 'identity'), 'identity')
            self.assertFalse((root / 'fixture-preparation.json').exists())
            def fail():
                raise subprocess.CalledProcessError(7, ['old', '--migrate-only'], 'combined stdout/stderr', None)
            with self.assertRaises(subprocess.CalledProcessError):
                hosted.fixture_subprocess(root, 'migration', fail)
            receipt = json.loads((root / 'fixture-preparation.json').read_text())
            self.assertEqual(receipt['stdout'], 'combined stdout/stderr')
            self.assertIsNone(receipt['stderr'])
            self.assertNotIn('stdout_base64', receipt)

    def test_cpu_failure_preserves_exporter_tail_under_errexit(self):
        script = ('set -euo pipefail\n'
                  'python3() { printf "synthetic CPU traceback\\n" >&2; return 19; }\n'
                  + hosted.CPU_EXPORT
                  + 'printf "JOURNAL\\nSTATUS\\nPOWEROFF\\n"\n')
        result = subprocess.run(['bash', '-c', script], capture_output=True, text=True, check=True)
        self.assertIn('synthetic CPU traceback', result.stderr)
        marker = [line for line in result.stdout.splitlines() if line.startswith('PHOENIX_CPU202_FAILURE=')]
        self.assertEqual(len(marker), 1)
        self.assertEqual(json.loads(marker[0].split('=', 1)[1]), {'status': 'failed', 'returncode': 19})
        self.assertTrue(result.stdout.endswith('JOURNAL\nSTATUS\nPOWEROFF\n'))
        rendered = hosted.render(data())
        start = rendered.index("cpu = [json.loads")
        end = rendered.index("assert report['controller_commit']", start)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with self.assertRaisesRegex(AssertionError, 'CPU export failed'):
                exec(rendered[start:end], {'json': json, 'path': root, 'lines': marker})
            receipt = json.loads((root / 'cpu202.json').read_text())
            self.assertEqual(receipt, {'status': 'failed', 'failures': [{'status': 'failed', 'returncode': 19}]})

    def receipts(self, root, valid):
        for case in hosted.CASES:
            directory = root / case
            directory.mkdir()
            (directory / 'report.json').write_text(json.dumps({
                'case': case, 'phase': 'passed', 'published_release': valid,
                'semantic': {'complete_ledger': valid['ledger']}}))
            (directory / 'cpu202.json').write_text(json.dumps({
                'identity': {'git_sha': hosted.SOURCE, 'version': valid['version']},
                'binary_sha256': valid['asset_sha256'], 'cpu_flags': [['sse', 'sse2']]}))

    def summarize(self, root, valid):
        with patch.object(hosted, 'checked_binding', return_value=valid), patch.object(binding, 'digest', return_value='d' * 64), patch('sys.stdout', new_callable=io.StringIO):
            self.assertEqual(hosted.summarize(root), 1)
        return json.loads((root / 'qualification-summary.json').read_text())

    def test_even_complete_lifecycle_receipts_never_full_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            valid = data()
            self.receipts(root, valid)
            report = self.summarize(root, valid)
            self.assertTrue(report['published_lifecycle'])
            self.assertFalse(report['full_qualification'])
            self.assertFalse(report['successor_runtime_delivery'])
            self.assertEqual(report['status'], 'pending')
            self.assertIn('genuine201', report['runtime_blocker'])

    def test_missing_or_wrong_cpu_identity_flags_and_ledger_fail(self):
        mutations = [('cpu202.json', 'binary_sha256', 'wrong'),
                     ('cpu202.json', 'identity', {'git_sha': 'c' * 40, 'version': 'wrong'}),
                     ('cpu202.json', 'cpu_flags', [['avx']]),
                     ('cpu202.json', 'cpu_flags', []),
                     ('report.json', 'semantic', {'complete_ledger': [[202, 'wrong']]}),
                     ('report.json', 'phase', 'failed')]
        for name, key, value in mutations:
            with self.subTest(key=key), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                valid = data()
                self.receipts(root, valid)
                path = root / 'cutover' / name
                changed = json.loads(path.read_text())
                changed[key] = value
                path.write_text(json.dumps(changed))
                self.assertFalse(self.summarize(root, valid)['published_lifecycle'])
        with tempfile.TemporaryDirectory() as directory:
            report = self.summarize(Path(directory), data())
            self.assertEqual(len(report['failures']), 8)

    def test_missing_binding_still_emits_pending_summary(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with patch.object(hosted, 'checked_binding', side_effect=RuntimeError('not bound')), patch('sys.stdout', new_callable=io.StringIO):
                self.assertEqual(hosted.summarize(root), 1)
            report = json.loads((root / 'qualification-summary.json').read_text())
            self.assertFalse(report['published_lifecycle'])
            self.assertIsNone(report['release_binding_sha256'])
            self.assertEqual(report['failures'][0]['gate'], 'release_binding')

    def test_download_has_exact_official_asset_selection_and_no_execution(self):
        valid = data()
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory) / 'candidate'
            def execute(*args, **kwargs):
                if args[0] == 'gh':
                    for name in hosted.ASSETS:
                        (root / name).write_text('synthetic')
                    (root / 'SHA256SUMS').write_text(''.join('a' * 64 + '  ' + name + '\n' for name in hosted.ASSETS[:2]))
                    return b''
                self.assertEqual(args[:2], ('git', 'show'))
                return b'synthetic registry'
            with patch.object(hosted, 'admission', return_value=valid), patch.object(hosted, 'run', side_effect=execute) as calls, patch.object(binding, 'digest', return_value='a' * 64), patch.object(binding, 'registry'):
                hosted.download(root)
            call = calls.call_args_list[0].args
            self.assertEqual(call[:4], ('gh', 'release', 'download', hosted.TAG))
            selected = [call[index + 1] for index, value in enumerate(call) if value == '--pattern']
            self.assertEqual(selected, list(hosted.ASSETS))
            self.assertEqual(calls.call_count, 2)

    def test_registered_route_calls_same_revision_without_historical_candidate_execution(self):
        workflow = (ROOT / '.github/workflows/qualify-systemd-lifecycle.yml').read_text()
        published = workflow.split('  published202:\n', 1)[1].split('  lifecycle:\n', 1)[0]
        self.assertIn("github.event_name == 'workflow_dispatch'", published)
        self.assertIn("inputs.qualification == 'published202'", published)
        self.assertIn("github.ref == 'refs/heads/qualify/systemd-prefix65-to201'", published)
        self.assertIn('uses: ./.github/workflows/qualify-published-systemd202.yml', published)
        self.assertNotIn('secrets:', published)
        historical = workflow.split('  lifecycle:\n', 1)[1].split('    runs-on:', 1)[0]
        self.assertIn("inputs.qualification == 'historical201'", historical)
        frozen = '7b4329de18bc24f3c6e7ae85be500b5681adb7b9'
        self.assertIn("github.event.pull_request.head.sha == '" + frozen + "'", historical)
        self.assertIn("github.sha == '" + frozen + "'", historical)

    def test_workflow_dispatch_only_and_no_candidate_artifact_substitution(self):
        workflow = (ROOT / '.github/workflows/qualify-published-systemd202.yml').read_text()
        self.assertIn('  workflow_dispatch:', workflow)
        self.assertIn('  workflow_call:', workflow)
        self.assertNotIn('pull_request:', workflow)
        self.assertNotIn('actions: write', workflow)
        self.assertNotIn('download-artifact', workflow)
        self.assertNotIn('cargo ', workflow)
        self.assertNotIn('matrix:', workflow)
        self.assertIn('if: always()', workflow)
        self.assertIn('hosted.py summarize', workflow)


if __name__ == '__main__':
    unittest.main()
