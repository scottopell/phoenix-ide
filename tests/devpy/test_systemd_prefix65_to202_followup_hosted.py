"""Offline guards for the single-guest runtime-only follow-up renderer."""
import base64
import gzip
import hashlib
import importlib.util
import io
import json
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
HERE = ROOT / 'docs/qa/systemd-prefix65-to202'


def load(name):
    spec = importlib.util.spec_from_file_location('followup_hosted_test_' + name, HERE / (name + '.py'))
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return module


binding = load('binding')
with patch.dict(sys.modules, {'binding': binding}):
    transport = load('transport')
    with patch.dict(sys.modules, {'transport': transport}):
        hosted = load('hosted')
        with patch.dict(sys.modules, {'binding': binding, 'hosted': hosted, 'transport': transport}):
            followup = load('followup_hosted')


def data():
    return dict(format='phoenix-published-schema65-to202-v1', git_sha=hosted.SOURCE,
                version='0.13.2-rc.39', release_tag=hosted.TAG, asset_name=binding.ASSET,
                asset_sha256='a' * 64, registry_sha256='b' * 64,
                ledger=[[v, 'synthetic-' + str(v)] for v in binding.VERSIONS[:-1]]
                + [[202, 'subagent_successor_parent_access']],
                verification={'evidence': ['offline synthetic test only'],
                              'asset_sha256': {name: 'a' * 64 for name in hosted.ASSETS}})


class RuntimeFollowupHostedTests(unittest.TestCase):
    def test_renderer_stages_entry_and_runs_only_runtime_followup(self):
        rendered = followup.render(data())
        self.assertIn('for case_name in cutover; do', rendered)
        self.assertNotIn('for case_name in cutover premarker', rendered)
        invocation = ('runtime_followup.py --source65 /root/qa-inputs/schema65.sqlite '
                      '--frozen201 /root/qa-inputs/frozen201-binary '
                      '--candidate /root/qa-inputs/candidate-binary '
                      '--data-dir /var/lib/phoenix-prefix65-qa/runtime '
                      '--plan /root/qa-inputs/runtime-source/docs/qa/systemd-prefix65-to202/runtime-plan.json '
                      '--binding /root/qa-inputs/release-binding.json')
        self.assertIn(invocation, rendered)
        self.assertNotIn('guest_lifecycle.py start', rendered)
        self.assertIn('runtime-source/docs/qa/systemd-prefix65-to202/runtime_followup.py', rendered)
        self.assertIn('PHOENIX_FOLLOWUP_REPORT=', rendered)
        self.assertIn("report.get('full_qualification') is False", rendered)
        self.assertIn("member.name == 'runtime-followup-evidence.json'", rendered)
        self.assertIn("'avx','avx2','bmi1','bmi2'", rendered)
        self.assertIn("'unsafe archive path'", rendered)

    def test_recipe_uses_nested_runtime_source_path_and_restores_transport(self):
        original_render = hosted.render
        original_recipe = transport.RECIPE_FILES
        original_files = transport.RUNTIME_FILES
        observed = []

        def observe_recipe(binding_data):
            observed.extend(transport.RECIPE_FILES)
            return original_render(binding_data)

        with patch.object(hosted, 'render', side_effect=observe_recipe):
            followup.render(data())
        self.assertIn('runtime-source/' + followup.RUNTIME_FILE, observed)
        self.assertNotIn('runtime-source/runtime_followup.py', observed)
        self.assertEqual(transport.RECIPE_FILES, original_recipe)
        self.assertEqual(transport.RUNTIME_FILES, original_files)

    def test_failed_guest_runner_does_not_trigger_bootstrap_poweroff(self):
        text = followup.render(data())
        invocation = next(line for line in text.splitlines() if line.startswith('if python3 /root/qa-inputs/runtime-source/'))
        result = subprocess.run(['bash', '-Eeuo', 'pipefail', '-c',
                                 "trap 'echo UNEXPECTED_BOOTSTRAP_FAILURE; exit 9' ERR\n"
                                 'python3() { return 1; }\n' + invocation + '\necho EXPORTER_CAN_FINISH'],
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('PHOENIX_FOLLOWUP_RUNNER_FAILED', result.stdout)
        self.assertIn('EXPORTER_CAN_FINISH', result.stdout)
        self.assertNotIn('UNEXPECTED_BOOTSTRAP_FAILURE', result.stdout)

    def test_rendered_script_has_valid_bash_syntax(self):
        checked = subprocess.run(['bash', '-n'], input=followup.render(data()),
                                 text=True, capture_output=True)
        self.assertEqual(checked.returncode, 0, checked.stderr)

    def test_rendered_validator_retains_bounded_failure_evidence(self):
        rendered = followup.render(data())
        anchor = '  if ! python3 - "$case_dir" "$case_name" "$controller" "$result" <<\'PY\'\n'
        validator = rendered.split(anchor, 1)[1].split('\nPY\n', 1)[0]
        for component_passed, full_qualification, error in (
                (False, False, 'runtime component did not pass'),
                (True, True, 'runtime follow-up cannot claim the full gate'),
                (True, False, None)):
            with self.subTest(component_passed=component_passed,
                              full_qualification=full_qualification), tempfile.TemporaryDirectory() as tmp:
                case = Path(tmp) / 'cutover'
                case.mkdir()
                report = {'component_passed': component_passed,
                          'full_qualification': full_qualification,
                          'candidate_git_sha': 'c' * 40,
                          'candidate_sha256': 'd' * 64,
                          'failures': [] if component_passed else ['synthetic runtime failure']}
                content = json.dumps(report).encode()
                tar_bytes = io.BytesIO()
                with tarfile.open(fileobj=tar_bytes, mode='w') as archive:
                    member = tarfile.TarInfo('runtime-followup-evidence.json')
                    member.size = len(content)
                    archive.addfile(member, io.BytesIO(content))
                payload = gzip.compress(tar_bytes.getvalue())
                cpu = {'identity': {'git_sha': report['candidate_git_sha']},
                       'binary_sha256': report['candidate_sha256'],
                       'cpu_flags': [['sse', 'sse2']]}
                (case / 'serial-normalized.log').write_text(
                    'PHOENIX_FOLLOWUP_REPORT=' + json.dumps(report) + '\n'
                    + 'PHOENIX_CPU202=' + json.dumps(cpu) + '\n'
                    + 'PHOENIX_RUNTIME_ARCHIVE=' + hashlib.sha256(payload).hexdigest()
                    + ':' + base64.b64encode(payload).decode() + '\n')
                checked = subprocess.run(
                    [sys.executable, '-c', validator, str(case), 'cutover', 'controller', '0'],
                    text=True, capture_output=True)
                if error:
                    self.assertNotEqual(checked.returncode, 0)
                    self.assertIn(error, checked.stderr)
                else:
                    self.assertEqual(checked.returncode, 0, checked.stderr)
                self.assertEqual((case / 'runtime-evidence.tar.gz').read_bytes(), payload)
                self.assertEqual(json.loads((case / 'runtime-followup-evidence.json').read_text()), report)
                receipt = json.loads((case / 'runtime-followup-report.json').read_text())
                self.assertEqual(receipt['report'], report)
                self.assertEqual(receipt['status'],
                                 'component_passed' if component_passed else 'component_failed')
                self.assertIs(receipt['full_qualification'], False)
                with patch.object(hosted, 'checked_binding', return_value=data()):
                    self.assertEqual(followup.validate(Path(tmp)), 1)
                summary = json.loads((Path(tmp) / 'runtime-followup-summary.json').read_text())
                self.assertIs(summary['full_qualification'], False)
                if not component_passed:
                    self.assertIs(summary['runtime_component'], False)
                    self.assertIn('runtime component failed', summary['failures'])

    def test_component_summary_cannot_be_full_gate_or_pass_exit(self):
        self.assertFalse(followup.validate.__annotations__.get('return') is True)
        source = (HERE / 'followup_hosted.py').read_text()
        self.assertIn("'full_qualification': False", source)
        self.assertIn("return 1", source)


if __name__ == '__main__':
    unittest.main()
