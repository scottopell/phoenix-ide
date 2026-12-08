"""Offline orchestration tests. No download, candidate, provider or VM execution."""
import copy
import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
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

    def test_workflow_dispatch_only_and_no_candidate_artifact_substitution(self):
        workflow = (ROOT / '.github/workflows/qualify-published-systemd202.yml').read_text()
        self.assertIn('  workflow_dispatch:', workflow)
        self.assertNotIn('pull_request:', workflow)
        self.assertNotIn('actions: write', workflow)
        self.assertNotIn('download-artifact', workflow)
        self.assertNotIn('cargo ', workflow)
        self.assertNotIn('matrix:', workflow)
        self.assertIn('if: always()', workflow)
        self.assertIn('hosted.py summarize', workflow)


if __name__ == '__main__':
    unittest.main()
