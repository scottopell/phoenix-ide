"""Offline orchestration tests. No download, candidate, provider or VM execution."""
import copy
import hashlib
import gzip
import warnings
from zipfile import ZipFile
from contextlib import ExitStack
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
import tarfile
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
    def frozen_metadata(self):
        return {'id': hosted.FROZEN_ARTIFACT, 'name': 'baseline-linux-candidate-' + hosted.FROZEN_SOURCE,
                'expired': False, 'size_in_bytes': 56316896,
                'digest': 'sha256:' + hosted.FROZEN_ARCHIVE_SHA256,
                'url': 'https://api.github.com/' + hosted.FROZEN_API,
                'archive_download_url': 'https://api.github.com/' + hosted.FROZEN_API + '/zip',
                'workflow_run': {'id': hosted.FROZEN_RUN, 'head_sha': hosted.FROZEN_SOURCE,
                                 'repository_id': 1152151096, 'head_repository_id': 1152151096,
                                 'head_branch': 'qualify/systemd-prefix65-to201'}}

    def frozen_download(self, root, *, metadata_change=None, members=None,
                        archive_pin=None, binary_pin=None, build_id=None):
        binary = b'offline synthetic binary; never executed'
        buffer = io.BytesIO()
        with warnings.catch_warnings(), ZipFile(buffer, 'w') as archive:
            warnings.simplefilter('ignore', UserWarning)
            for member in members if members is not None else [binding.ASSET, '../not-extracted']:
                archive.writestr(member, binary)
        archive_bytes = buffer.getvalue()
        metadata = self.frozen_metadata()
        # Synthetic archives use their own hashes; historical checks independently test real pins.
        expected_archive = archive_pin or hashlib.sha256(archive_bytes).hexdigest()
        metadata['digest'] = 'sha256:' + expected_archive
        if metadata_change:
            metadata_change(metadata)
        identity = {'git_sha': hosted.FROZEN_SOURCE, 'version': '0.13.2-rc.38'}
        def execute(*args, **kwargs):
            if args == ('gh', 'api', hosted.FROZEN_API):
                return json.dumps(metadata).encode()
            self.assertEqual(args, ('readelf', '-n', str(root / 'frozen201-receipts/verified-binary')))
            return 'Build ID: ' + (build_id or hosted.FROZEN_BUILD_ID) + '\n'
        def download(command, **kwargs):
            if metadata_change:
                self.fail('archive download attempted before provenance admission')
            self.assertEqual(command, ['gh', 'api', hosted.FROZEN_API + '/zip'])
            self.assertTrue(kwargs['check'])
            self.assertEqual(kwargs['timeout'], 300)
            kwargs['stdout'].write(archive_bytes)
        with ExitStack() as stack:
            stack.enter_context(patch.object(hosted, 'admission', return_value=data()))
            stack.enter_context(patch.object(hosted, 'frozen_history', return_value=({}, identity)))
            calls = stack.enter_context(patch.object(hosted, 'run', side_effect=execute))
            downloads = stack.enter_context(patch.object(hosted.subprocess, 'run', side_effect=download))
            stack.enter_context(patch.object(hosted, 'FROZEN_ARCHIVE_SHA256', expected_archive))
            stack.enter_context(patch.object(hosted, 'FROZEN_BINARY_SHA256', binary_pin or hashlib.sha256(binary).hexdigest()))
            stack.enter_context(patch.object(hosted, 'FROZEN_BINARY_SIZE', len(binary)))
            hosted.fixture_exporter(root)
        return binary, calls, downloads

    def test_frozen_exporter_stages_only_verified_binary_and_private_receipts(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            binary, calls, downloads = self.frozen_download(root)
            self.assertEqual((root / 'frozen201-binary').read_bytes(), binary)
            self.assertEqual(calls.call_count, 2)
            self.assertEqual(downloads.call_count, 1)
            provenance = json.loads((root / 'frozen201-provenance.json').read_text())
            self.assertEqual(provenance['artifact_id'], hosted.FROZEN_ARTIFACT)
            self.assertEqual(provenance['source_sha'], hosted.FROZEN_SOURCE)
            self.assertEqual(provenance['build_id'], hosted.FROZEN_BUILD_ID)
            self.assertEqual(provenance['binary_sha256'], hashlib.sha256(binary).hexdigest())
            self.assertEqual((root / 'frozen201-binary').stat().st_mode & 0o777, 0o700)
            self.assertEqual((root / 'frozen201-receipts').stat().st_mode & 0o777, 0o700)
            for path in (root / 'frozen201-receipts').iterdir():
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            self.assertEqual((root / 'frozen201-provenance.json').stat().st_mode & 0o777, 0o600)
            self.assertFalse((root / 'not-extracted').exists())
            self.assertFalse((root.parent / 'not-extracted').exists())

    def test_frozen_exporter_rejects_all_fresh_provenance_substitutions(self):
        mutations = [('id', 1), ('name', 'wrong'), ('expired', True), ('size_in_bytes', 1),
                     ('digest', 'sha256:' + '0' * 64), ('url', 'wrong'), ('archive_download_url', 'wrong')]
        mutations += [('workflow_run.' + key, value) for key, value in
                      [('id', 1), ('head_sha', '0' * 40), ('repository_id', 1),
                       ('head_repository_id', 1), ('head_branch', 'wrong')]]
        for key, value in mutations:
            def mutate(metadata):
                if key.startswith('workflow_run.'):
                    metadata['workflow_run'][key.split('.')[1]] = value
                else:
                    metadata[key] = value
            with self.subTest(key=key), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                with self.assertRaisesRegex(RuntimeError, 'fresh artifact provenance mismatch'):
                    self.frozen_download(root, metadata_change=mutate)
                self.assertFalse((root / 'frozen201-binary').exists())

    def test_frozen_exporter_hash_member_and_buildid_fail_closed(self):
        cases = [({'archive_pin': '0' * 64}, 'archive hash mismatch'),
                 ({'binary_pin': '0' * 64}, 'binary hash mismatch'),
                 ({'members': ['nested/' + binding.ASSET]}, 'exact binary member'),
                 ({'members': [binding.ASSET, binding.ASSET]}, 'exact binary member'),
                 ({'build_id': '0' * 40}, 'ELF BuildID mismatch')]
        for options, message in cases:
            with self.subTest(message=message), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                with self.assertRaisesRegex(RuntimeError, message):
                    self.frozen_download(root, **options)
                self.assertFalse((root / 'frozen201-binary').exists())
                self.assertFalse((root / 'frozen201-provenance.json').exists())
        with tempfile.TemporaryDirectory() as directory, patch.object(hosted.zipfile, 'ZipFile') as reader:
            with self.assertRaisesRegex(RuntimeError, 'archive hash mismatch'):
                self.frozen_download(Path(directory), archive_pin='0' * 64)
            reader.assert_not_called()

    def test_frozen_exporter_is_hosted_only(self):
        with patch.dict(os.environ, {}, clear=True), patch.object(hosted, 'run') as execute:
            with self.assertRaisesRegex(RuntimeError, 'hosted Linux'):
                hosted.fixture_exporter(Path('/not-used'))
            execute.assert_not_called()

    def test_checked_in_frozen_history_and_source_rejection(self):
        manifest, identity = hosted.frozen_history()
        self.assertEqual(identity['git_sha'], hosted.FROZEN_SOURCE)
        for key, value in [('source_sha', '0' * 40), ('build_id', '0' * 40),
                           ('sha256', {binding.ASSET: '0' * 64})]:
            changed = dict(manifest, **{key: value})
            with self.subTest(key=key), tempfile.TemporaryDirectory() as directory:
                path = Path(directory) / 'manifest.json'
                path.write_text(json.dumps(changed))
                with patch.object(hosted, 'FROZEN_MANIFEST', path), patch.object(hosted, 'run', return_value=b'tracked'):
                    with self.assertRaisesRegex(RuntimeError, 'historical .* identity mismatch'):
                        hosted.frozen_history()

    def test_workflow_stages_exporter_in_order_and_retains_provenance_not_binary(self):
        workflow = (ROOT / '.github/workflows/qualify-published-systemd202.yml').read_text()
        self.assertLess(workflow.index('hosted.py download'), workflow.index('hosted.py fixture-exporter'))
        self.assertLess(workflow.index('hosted.py fixture-exporter'), workflow.index('hosted.py fixtures'))
        self.assertIn('  actions: read', workflow)
        upload = workflow.split('uses: actions/upload-artifact@', 1)[1]
        self.assertIn('frozen201-provenance.json', upload)
        self.assertIn('frozen201-receipts/artifact.zip', upload)
        self.assertNotIn('frozen201-binary', upload)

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
        for name in transport.RUNTIME_FILES:
            self.assertIn(
                'install -D -m 600 "$repo/' + name + '" "$payload/runtime-source/' + name + '"',
                rendered,
            )
            self.assertIn('runtime-source/' + name, transport.RECIPE_FILES)
        self.assertIn('cp -R /mnt/runtime-source /root/qa-inputs/', rendered)
        self.assertIn(transport.SOURCE_CLOSURE_CHECK, rendered)
        self.assertIn(
            'install -m 700 "$candidate_dir/frozen201-binary" "$payload/frozen201-binary"',
            rendered,
        )
        self.assertIn('frozen201-provenance.json', transport.RECIPE_FILES)
        with tempfile.TemporaryDirectory() as directory:
            script = Path(directory) / 'transport.sh'
            script.write_text(rendered)
            subprocess.run(['bash', '-n', str(script)], check=True, capture_output=True)

    def test_guest_runtime_staging_copies_without_preserving_ownership(self):
        metadata = 'docs/qa/systemd-prefix65-to201/receipts/baseline-2da55e5c/candidate-metadata.json'
        self.assertIn(metadata, transport.RUNTIME_FILES)
        self.assertEqual(transport.RUNTIME_FILES.count(metadata), 1)
        rendered = hosted.render(data())
        start = rendered.index('cp -R /mnt/runtime-source /root/qa-inputs/\n')
        end = rendered.index('chmod 700 /root/qa-inputs/frozen201-binary\n', start)
        end += len('chmod 700 /root/qa-inputs/frozen201-binary\n')
        staging = rendered[start:end]
        self.assertEqual(staging.splitlines()[0], 'cp -R /mnt/runtime-source /root/qa-inputs/')
        self.assertLess(start, rendered.index('find /root/qa-inputs -type d -exec chmod 700 {} +'))
        self.assertLess(
            rendered.index('find /root/qa-inputs -type d -exec chmod 700 {} +'),
            rendered.index('find /root/qa-inputs -type f -exec chmod 600 {} +'),
        )
        self.assertLess(rendered.index('find /root/qa-inputs -type f -exec chmod 600 {} +'), end)
        self.assertLess(end, rendered.index('python3 /root/qa-inputs/guest_lifecycle.py start'))

        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            mount, inputs = root / 'mnt', root / 'qa-inputs'
            source = mount / 'runtime-source'
            source.mkdir(parents=True)
            inputs.mkdir()
            for name in transport.RUNTIME_FILES:
                target = source / name
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_bytes((ROOT / name).read_bytes())
                target.chmod(0o644)
            (mount / 'frozen201-binary').write_bytes(b'offline fixture; never executed')
            (mount / 'frozen201-provenance.json').write_text('{}')

            def closure():
                return {
                    str(path.relative_to(source)): (
                        path.stat().st_mode, path.stat().st_uid, path.stat().st_gid,
                        path.read_bytes() if path.is_file() else None,
                    )
                    for path in [source, *source.rglob('*')]
                }

            before = closure()
            # Only the extracted staging commands run, against disposable paths.
            local = staging.replace('/mnt/', str(mount) + '/')
            local = local.replace('/root/qa-inputs', str(inputs))
            subprocess.run(['bash', '-eu', '-c', local], check=True, capture_output=True)
            self.assertEqual(closure(), before)
            for path in [inputs, *inputs.rglob('*')]:
                with self.subTest(path=path.relative_to(inputs)):
                    self.assertEqual(path.stat().st_uid, os.getuid())
                    expected = 0o700 if path.is_dir() or path.name == 'frozen201-binary' else 0o600
                    self.assertEqual(path.stat().st_mode & 0o777, expected)
            for name in transport.RUNTIME_FILES:
                self.assertEqual((inputs / 'runtime-source' / name).read_bytes(), (source / name).read_bytes())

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

    def source65_download(self, destination, *, metadata_change=None, archive_pin=None,
                          member_change=None, member_pin=None, failure_stage=None, admitted=True):
        contents = {'manifest.json': b'{ "source_commit": "original controller", "synthetic_fixture": true }\n',
                    'schema65.sqlite': b'offline standalone synthetic database',
                    'phoenix_ide_old': b'offline historical executable; never run'}
        pins = {name: (len(value), hashlib.sha256(value).hexdigest()) for name, value in contents.items()}
        if member_pin:
            pins['schema65.sqlite'] = (pins['schema65.sqlite'][0], member_pin)
        members = [('_temp/published202-input/' + name, value, 0o100600) for name, value in contents.items()]
        members += [('../not-extracted', b'ignored', 0o100600)]
        if member_change:
            member_change(members)
        buffer = io.BytesIO()
        with warnings.catch_warnings(), ZipFile(buffer, 'w') as archive:
            warnings.simplefilter('ignore', UserWarning)
            for name, value, mode in members:
                info = hosted.zipfile.ZipInfo(name)
                info.create_system = 3
                info.external_attr = mode << 16
                archive.writestr(info, value)
        archive_bytes = buffer.getvalue()
        archive_sha = archive_pin or hashlib.sha256(archive_bytes).hexdigest()
        metadata = {'id': hosted.SOURCE65_ARTIFACT,
                    'name': 'published-systemd202-' + hosted.SOURCE65_CONTROLLER + '-' + str(hosted.SOURCE65_RUN) + '-1',
                    'expired': False, 'size_in_bytes': len(archive_bytes), 'digest': 'sha256:' + archive_sha,
                    'url': 'https://api.github.com/' + hosted.SOURCE65_API,
                    'archive_download_url': 'https://api.github.com/' + hosted.SOURCE65_API + '/zip',
                    'workflow_run': {'id': hosted.SOURCE65_RUN, 'head_sha': hosted.SOURCE65_CONTROLLER,
                                     'repository_id': 1152151096, 'head_repository_id': 1152151096,
                                     'head_branch': 'qualify/systemd-prefix65-to201'}}
        if metadata_change:
            metadata_change(metadata)
        def fail(stage, command):
            if failure_stage == stage:
                raise subprocess.CalledProcessError(23, command, b'failure stdout\xff\n', b'failure stderr\xfe\n')
        def execute(*args, **kwargs):
            self.assertEqual(args, ('gh', 'api', hosted.SOURCE65_API))
            fail('source65_metadata', list(args))
            return json.dumps(metadata).encode()
        def download(command, **kwargs):
            if metadata_change:
                self.fail('archive download attempted before provenance admission')
            self.assertEqual(command, ['gh', 'api', hosted.SOURCE65_API + '/zip'])
            self.assertTrue(kwargs['check'])
            self.assertEqual(kwargs['timeout'], 300)
            fail('source65_archive', command)
            kwargs['stdout'].write(archive_bytes)
        def approve(db, ledger):
            self.assertEqual(db, destination / 'schema65.sqlite')
            self.assertEqual(ledger, data()['ledger'][:65])
            for name, content in contents.items():
                self.assertEqual((destination / name).read_bytes(), content)
            if not admitted:
                raise RuntimeError('source65 digest/ledger mismatch')
        guest = types.SimpleNamespace(approved_source65=unittest.mock.Mock(side_effect=approve))
        with ExitStack() as stack:
            stack.enter_context(patch.object(hosted, 'admission', return_value=data()))
            stack.enter_context(patch.object(hosted, 'run', side_effect=execute))
            stack.enter_context(patch.object(hosted.subprocess, 'run', side_effect=download))
            stack.enter_context(patch.object(hosted, 'SOURCE65_MEMBERS', pins))
            stack.enter_context(patch.object(hosted, 'SOURCE65_ARCHIVE_SIZE', len(archive_bytes)))
            stack.enter_context(patch.object(hosted, 'SOURCE65_ARCHIVE_SHA256', archive_sha))
            stack.enter_context(patch.dict(sys.modules, {'runtime_guest': guest}))
            hosted.fixtures(destination)
        return contents, guest

    def test_archived_fixture_retains_original_bytes_and_private_receipts(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory) / 'inputs'
            contents, guest = self.source65_download(destination)
            guest.approved_source65.assert_called_once()
            for name, content in contents.items():
                self.assertEqual((destination / name).read_bytes(), content)
                self.assertEqual((destination / name).stat().st_mode & 0o777,
                                 0o700 if name == 'phoenix_ide_old' else 0o600)
            receipts = destination / 'synthetic-source-receipts'
            self.assertEqual(receipts.stat().st_mode & 0o777, 0o700)
            for path in receipts.iterdir():
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            self.assertEqual((receipts / 'archive-sha256.txt').read_text(),
                             binding.digest(receipts / 'artifact.zip') + '  artifact.zip\n')
            self.assertEqual(json.loads((receipts / 'member-sha256.json').read_text()),
                             {name: hashlib.sha256(value).hexdigest() for name, value in contents.items()})
            self.assertFalse((destination / 'not-extracted').exists())
            self.assertFalse((destination.parent / 'not-extracted').exists())

    def test_archived_fixture_rejects_fresh_metadata_substitutions_before_download(self):
        mutations = [('id', 1), ('name', 'wrong'), ('expired', True), ('size_in_bytes', 1),
                     ('digest', 'sha256:' + '0' * 64), ('url', 'wrong'), ('archive_download_url', 'wrong')]
        mutations += [('workflow_run.' + key, value) for key, value in
                      [('id', 1), ('head_sha', '0' * 40), ('repository_id', 1),
                       ('head_repository_id', 1), ('head_branch', 'wrong')]]
        for key, value in mutations:
            def mutate(metadata):
                if key.startswith('workflow_run.'):
                    metadata['workflow_run'][key.split('.')[1]] = value
                else:
                    metadata[key] = value
            with self.subTest(key=key), tempfile.TemporaryDirectory() as directory:
                destination = Path(directory) / 'inputs'
                with self.assertRaisesRegex(RuntimeError, 'source65 fresh artifact provenance mismatch'):
                    self.source65_download(destination, metadata_change=mutate)
                self.assertFalse((destination / 'schema65.sqlite').exists())
                self.assertTrue((destination / 'synthetic-source-receipts/artifact-metadata.json').exists())

    def test_archived_fixture_rejects_archive_and_member_substitutions(self):
        cases = [({'archive_pin': '0' * 64}, 'archive hash/size mismatch'),
                 ({'member_pin': '0' * 64}, 'member hash/size mismatch'),
                 ({'member_change': lambda rows: rows.pop(0)}, 'exact member missing'),
                 ({'member_change': lambda rows: rows.append(rows[0])}, 'exact member missing or duplicated'),
                 ({'member_change': lambda rows: rows.__setitem__(0, (rows[0][0], b'wrong size', rows[0][2]))},
                  'bounded regular file'),
                 ({'member_change': lambda rows: rows.__setitem__(0, (rows[0][0], rows[0][1], 0o120777))},
                  'bounded regular file')]
        for options, message in cases:
            with self.subTest(message=message), tempfile.TemporaryDirectory() as directory:
                destination = Path(directory) / 'inputs'
                with self.assertRaisesRegex(RuntimeError, message):
                    self.source65_download(destination, **options)
                for name in hosted.SOURCE65_MEMBERS:
                    self.assertFalse((destination / name).exists())
        with tempfile.TemporaryDirectory() as directory, patch.object(hosted.zipfile, 'ZipFile') as reader:
            with self.assertRaisesRegex(RuntimeError, 'archive hash/size mismatch'):
                self.source65_download(Path(directory) / 'inputs', archive_pin='0' * 64)
            reader.assert_not_called()

    def test_archived_fixture_still_requires_runtime_source65_approval(self):
        with tempfile.TemporaryDirectory() as directory:
            destination = Path(directory) / 'inputs'
            with self.assertRaisesRegex(RuntimeError, 'source65 digest/ledger mismatch'):
                self.source65_download(destination, admitted=False)
            self.assertIn(b'original controller', (destination / 'manifest.json').read_bytes())

    def test_fixture_subprocess_failure_retains_source_download_receipts(self):
        for stage in ('source65_metadata', 'source65_archive'):
            with self.subTest(stage=stage), tempfile.TemporaryDirectory() as directory:
                destination = Path(directory) / 'inputs'
                with self.assertRaises(subprocess.CalledProcessError) as failure:
                    self.source65_download(destination, failure_stage=stage)
                receipt_path = destination / 'fixture-preparation.json'
                self.assertEqual(receipt_path.stat().st_mode & 0o777, 0o600)
                receipt = json.loads(receipt_path.read_text())
                self.assertEqual(receipt['stage'], stage)
                self.assertEqual(receipt['status'], 'failed')
                self.assertEqual(receipt['command'], failure.exception.cmd)
                self.assertEqual(receipt['returncode'], failure.exception.returncode)
                self.assertEqual(base64.b64decode(receipt['stdout_base64']), b'failure stdout\xff\n')
                self.assertEqual(base64.b64decode(receipt['stderr_base64']), b'failure stderr\xfe\n')
                self.assertIn('failure stdout', receipt['stdout'])
                self.assertIn('failure stderr', receipt['stderr'])
                self.assertFalse((destination / 'schema65.sqlite').exists())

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

    def component(self):
        return {'format': 'phoenix-runtime-journey-component-v1', 'component_passed': True,
                'scope': 'synthetic component only; source65 provenance remains caller-bound',
                'qualification': {'successor_runtime_delivery': False, 'exact_origin_retry': False,
                                  'foreign_scope_archive_runtime_refusals': False},
                'candidate': {'path': '/root/qa-inputs/candidate-binary', 'sha256': 'a' * 64}}

    def archive(self, root, component, *, name='runtime-journey-evidence.json', duplicate=False):
        encoded = (json.dumps(component, indent=2) + '\n').encode()
        buffer = io.BytesIO()
        with tarfile.open(fileobj=buffer, mode='w:gz') as archive:
            for _ in range(2 if duplicate else 1):
                member = tarfile.TarInfo(name)
                member.size = len(encoded)
                archive.addfile(member, io.BytesIO(encoded))
        path = root / 'cutover/runtime-evidence.tar.gz'
        path.write_bytes(buffer.getvalue())
        return binding.digest(path), hashlib.sha256(encoded).hexdigest()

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
        path = root / 'cutover/report.json'
        report = json.loads(path.read_text())
        report['runtime_component'] = self.component()
        report['runtime_archive_sha256'], _ = self.archive(root, report['runtime_component'])
        path.write_text(json.dumps(report))

    def summarize(self, root, valid):
        with patch.object(hosted, 'checked_binding', return_value=valid), patch('sys.stdout', new_callable=io.StringIO):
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
            self.assertIn('unmodified published executable', report['runtime_blocker'])
            self.assertIn('in-flight restart', report['runtime_blocker'])
            receipt = report['runtime_component_receipt']
            self.assertTrue(receipt['component_passed'])
            self.assertEqual(receipt['archive_path'], str(root / 'cutover/runtime-evidence.tar.gz'))
            archive_sha = binding.digest(root / 'cutover/runtime-evidence.tar.gz')
            component_sha = hashlib.sha256((json.dumps(self.component(), indent=2) + '\n').encode()).hexdigest()
            self.assertEqual(receipt['sha256'], component_sha)
            self.assertTrue(receipt['path'].endswith('!runtime-journey-evidence.json'))
            self.assertEqual(receipt['archive_sha256'], archive_sha)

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

    def test_runtime_summary_requires_bound_passed_component_without_qualification_claims(self):
        mutations = ('missing_archive', 'digest', 'component_mismatch', 'failed_component',
                     'missing_component', 'missing_qualification', 'true_qualification',
                     'nonboolean_qualification', 'missing_member', 'duplicate_member',
                     'unsafe_path', 'malformed_archive', 'oversized_archive', 'oversized_component',
                     'expanded_archive', 'truncated_archive', 'unsafe_member_type', 'missing_archive_digest')
        for mutation in mutations:
            with self.subTest(mutation=mutation), tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                valid = data()
                self.receipts(root, valid)
                report_path = root / 'cutover/report.json'
                report = json.loads(report_path.read_text())
                archive_path = root / 'cutover/runtime-evidence.tar.gz'
                if mutation == 'missing_archive':
                    archive_path.unlink()
                elif mutation == 'digest':
                    report['runtime_archive_sha256'] = '0' * 64
                elif mutation == 'missing_archive_digest':
                    del report['runtime_archive_sha256']
                elif mutation == 'expanded_archive':
                    archive_path.write_bytes(gzip.compress(b'x' * (64 * 1024 * 1024 + 1)))
                    report['runtime_archive_sha256'] = binding.digest(archive_path)
                elif mutation == 'truncated_archive':
                    archive_path.write_bytes(archive_path.read_bytes()[:20])
                    report['runtime_archive_sha256'] = binding.digest(archive_path)
                elif mutation == 'unsafe_member_type':
                    with tarfile.open(archive_path, 'w:gz') as archive:
                        member = tarfile.TarInfo('runtime-journey-evidence.json')
                        member.type = tarfile.SYMTYPE
                        member.linkname = '/not/extracted'
                        archive.addfile(member)
                    report['runtime_archive_sha256'] = binding.digest(archive_path)
                elif mutation == 'component_mismatch':
                    report['runtime_component']['scope'] = 'not archived'
                elif mutation == 'missing_component':
                    del report['runtime_component']
                elif mutation in {'failed_component', 'missing_qualification', 'true_qualification',
                                  'nonboolean_qualification', 'oversized_component'}:
                    component = report['runtime_component']
                    if mutation == 'failed_component':
                        component['component_passed'] = False
                    elif mutation == 'missing_qualification':
                        del component['qualification']
                    elif mutation == 'oversized_component':
                        component['padding'] = 'x' * (1024 * 1024)
                    else:
                        component['qualification']['exact_origin_retry'] = (
                            True if mutation == 'true_qualification' else 0)
                    report['runtime_archive_sha256'], _ = self.archive(root, component)
                elif mutation in {'missing_member', 'duplicate_member', 'unsafe_path'}:
                    report['runtime_archive_sha256'], _ = self.archive(
                        root, report['runtime_component'],
                        name={'missing_member': 'other.json', 'unsafe_path': '../escape'}.get(
                            mutation, 'runtime-journey-evidence.json'),
                        duplicate=mutation == 'duplicate_member')
                else:
                    archive_path.write_bytes(b'invalid gzip' if mutation == 'malformed_archive'
                                             else b'x' * (16 * 1024 * 1024 + 1))
                    report['runtime_archive_sha256'] = binding.digest(archive_path)
                report_path.write_text(json.dumps(report))
                result = self.summarize(root, valid)
                self.assertFalse(result['published_lifecycle'])
                self.assertFalse(result['full_qualification'])
                self.assertFalse(result['successor_runtime_delivery'])
                self.assertIsNone(result['runtime_component_receipt'])
                self.assertEqual(result['failures'][0]['case'], 'cutover')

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
