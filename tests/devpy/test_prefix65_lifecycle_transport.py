"""Historical 65-to-201 transport contracts; never boot QEMU or fetch payloads.

The unchanged hosted recipe copies scripts/systemd_deploy_helper.py from its
clean controller checkout. A real historical-only rerun therefore needs a
historical controller with that helper, not current production HEAD. These
parser/transport checks do not qualify current production admission.
"""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / 'docs/qa/systemd-prefix65-to201/kvm_lifecycle_probe.sh'
WORKFLOW = ROOT / '.github/workflows/qualify-systemd-lifecycle.yml'


class LifecycleTransportTests(unittest.TestCase):
    def setUp(self):
        self.source = SCRIPT.read_text()
        self.workflow = WORKFLOW.read_text()

    def test_historical_recipe_still_copies_its_controller_helper(self):
        self.assertIn('clean controller checkout required', self.source)
        self.assertIn('install -m 600 "$repo/scripts/systemd_deploy_helper.py" "$payload/helper.py"',
                      self.source)
        self.assertIn('retained helper identity anchor mismatch', self.source)

    def test_shell_and_embedded_python_parse_without_execution(self):
        subprocess.run(['bash', '-n', str(SCRIPT)], check=True)
        python_blocks = re.findall(r"<<'PY'\n(.*?)\nPY(?:\n|$)", self.source, re.S)
        self.assertGreaterEqual(len(python_blocks), 5)
        for index, block in enumerate(python_blocks):
            compile(block, f'{SCRIPT}:python-block-{index}', 'exec')
        for tag in ('GUEST',):
            for block in re.findall(r"<<'" + tag + r"'\n(.*?)\n" + tag + r'(?:\n|$)', self.source, re.S):
                subprocess.run(['bash', '-n'], input=block, text=True, check=True)

    def test_sourcing_is_refused_without_altering_shell(self):
        result = subprocess.run(['bash', '-c', 'source "$1"; test $? = 2', 'test', str(SCRIPT)],
                                text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('do not source', result.stderr)

    def test_local_admission_fails_before_any_provisioning(self):
        with tempfile.TemporaryDirectory() as tmp:
            environment = dict(os.environ, GITHUB_ACTIONS='false', RUNNER_ENVIRONMENT='self-hosted')
            result = subprocess.run(['bash', str(SCRIPT), tmp, tmp, str(Path(tmp) / 'evidence')],
                                    env=environment, text=True, capture_output=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((Path(tmp) / 'evidence').exists())
            self.assertTrue('github-hosted' in result.stderr or 'not root' in result.stderr)
        self.assertLess(self.source.index('RUNNER_ENVIRONMENT'), self.source.index('apt-get update'))
        self.assertIn("fcntl.ioctl(fd, 0xAE00, 0)", self.source)
        self.assertIn('free_kib >= 10 * 1024 * 1024', self.source)

    def test_eight_sequential_fresh_guests_are_networkless_and_rebootable(self):
        cases = 'cutover premarker postmarker postmarker-cli-recovery migration68-repair-replay postmarker-helper-tamper postmarker-config-tamper postmarker-lsof-unavailable'
        self.assertIn(f'for case_name in {cases}; do', self.source)
        loop = self.source.split(f'for case_name in {cases}; do', 1)[1]
        self.assertLess(loop.index('qemu-img create'), loop.index('qemu-system-x86_64 -machine'))
        self.assertLess(loop.index('wait "$qemu_pid"'), loop.index('rm -f "$tmp/overlay.qcow2"'))
        self.assertNotIn('-no-reboot', self.source)
        self.assertIn('-nic none', self.source)
        self.assertIn('-machine q35,accel=kvm -cpu qemu64', self.source)
        self.assertNotIn('virtfs', self.source)
        self.assertNotIn('9p', self.source)
        self.assertNotIn('accel=tcg', self.source)
        self.assertIn('timeout --signal=TERM --kill-after=15s 1200s', self.source)
        self.assertIn('kill -KILL -- "-$owned_pid"', self.source)
        self.assertNotIn('pkill', self.source)

    def test_exporter_survives_reboot_and_only_powers_off_terminal_or_timeout(self):
        exporter = self.source.split('cat > "$payload/guest-export.sh"', 1)[1].split('\nGUEST\n', 1)[0]
        self.assertIn('tick<600', exporter)
        self.assertIn('"$phase" == failed || "$phase" == passed', exporter)
        traps = [line for line in exporter.splitlines() if line.startswith('trap ')]
        self.assertEqual(len(traps), 1)
        self.assertTrue(traps[0].endswith(' ERR'))
        self.assertNotIn('poweroff', traps[0])
        self.assertLess(exporter.index('terminal_state_timeout'), exporter.index('systemctl poweroff'))
        self.assertIn('if [[ "$terminal" == true ]]; then systemctl poweroff; fi', exporter)
        self.assertIn('journalctl -b -1', exporter)
        self.assertIn('systemctl enable --now phoenix-prefix65-export.service', self.source)
        self.assertIn('WantedBy=multi-user.target', self.source)

    def test_evidence_uses_dedicated_non_tty_port_and_write_failure_blocks_poweroff(self):
        self.assertIn('-device virtserialport,chardev=qa,name=phoenix.qa', self.source)
        self.assertNotIn('exec > /dev/ttyS0', self.source)
        self.assertIn('"$case_dir/evidence.log" > "$case_dir/serial-normalized.log"', self.source)
        exporter = self.source.split('cat > "$payload/guest-export.sh"', 1)[1].split('\nGUEST\n', 1)[0].split('\n', 1)[1]
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            for command in ('logger', 'systemctl'):
                stub = path / command
                stub.write_text('#!/bin/bash\necho called >> "' + str(path / (command + '.called')) + '"\n')
                stub.chmod(0o755)
            # An unwritable channel must fail before any poweroff command, not
            # merely yield a missing receipt after a success-like shutdown.
            broken = exporter.replace('/dev/virtio-ports/phoenix.qa', str(path / 'absent' / 'channel'))
            result = subprocess.run(['bash', '-c', broken], env={**os.environ, 'PATH': str(path) + ':' + os.environ['PATH']}, capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertFalse((path / 'systemctl.called').exists())

    def test_exporter_is_the_only_guest_owner_of_exclusive_virtio_port(self):
        blocks = re.findall(r"<<'GUEST'\n(.*?)\nGUEST(?:\n|$)", self.source, re.S)
        self.assertEqual(len(blocks), 2)
        exporter, bootstrap = blocks
        self.assertEqual(exporter.count('exec > /dev/virtio-ports/phoenix.qa'), 1)
        self.assertNotIn('/dev/virtio-ports/phoenix.qa', bootstrap)
        self.assertEqual(self.source.count('exec > /dev/virtio-ports/phoenix.qa'), 1)

    def test_offline_dependencies_use_host_verified_jammy_repository(self):
        self.assertIn('signed-by=/usr/share/keyrings/ubuntu-archive-keyring.gpg', self.source)
        self.assertIn('https://archive.ubuntu.com/ubuntu jammy main', self.source)
        self.assertIn('Dir::State::status=/dev/null', self.source)
        self.assertIn('download lsof libtirpc3 libtirpc-common', self.source)
        self.assertNotIn('--allow-unauthenticated', self.source)
        guest = self.source.split('cat > "$payload/guest-bootstrap.sh"', 1)[1].split('\nGUEST\n', 1)[0]
        self.assertIn('dpkg -i /mnt/*.deb', guest)
        self.assertNotIn('apt-get', guest)
        self.assertNotIn('GH_TOKEN', guest)

    def test_workflow_uses_exact_artifact_and_source_no_build_or_guest_token(self):
        self.assertIn("head.ref == 'qualify/systemd-prefix65-to201'", self.workflow)
        self.assertIn('head.repo.full_name == github.repository', self.workflow)
        self.assertIn('ref: ${{ env.HEAD_SHA }}', self.workflow)
        self.assertIn('persist-credentials: false', self.workflow)
        self.assertIn('contents: read', self.workflow)
        self.assertIn('actions: read', self.workflow)
        self.assertNotIn('write', self.workflow)
        self.assertIn('runs/47840947541/artifacts', self.workflow)
        self.assertIn('artifacts/16071325040/zip', self.workflow)
        self.assertIn('8aef00f73747a2d05c5e998a9d99b6a162d59eee38bc7e4b359a8445980b1704', self.workflow)
        self.assertNotIn('cargo ', self.workflow)
        self.assertNotIn('build_baseline_candidate.sh', self.workflow)
        self.assertIn('PHOENIX_PREFIX65_GUEST_INPUT', self.workflow)
        self.assertIn('if: always()', self.workflow)
        lifecycle_step = self.workflow.split('- name: Eight sequential', 1)[1].split('- name: Retain', 1)[0]
        self.assertIn('timeout-minutes: 180', self.workflow)
        self.assertIn('Eight sequential disposable', self.workflow)
        self.assertIn('20-minute hard limit', self.workflow)
        self.assertNotIn('GH_TOKEN', lifecycle_step)

    def run_receipt(self, case='cutover', result='0', mutate=None, extra='', refusal_mutation=None):
        blocks = re.findall(r"<<'PY'\n(.*?)\nPY(?:\n|$)", self.source, re.S)
        parser = blocks[-1]
        fault_kinds = {
            'postmarker-helper-tamper': 'helper',
            'postmarker-config-tamper': 'config',
            'postmarker-lsof-unavailable': 'lsof',
        }
        report = dict(phase='passed', case=case, controller_commit='c' * 40,
                      manifest='/var/lib/phoenix-prefix65-qa/manifest.json',
                      initial_boot_id='00000000-0000-0000-0000-000000000001',
                      final_boot_id='00000000-0000-0000-0000-000000000001' if case == 'cutover' else '00000000-0000-0000-0000-000000000002',
                      result='activation_failed_rolled_back' if case == 'premarker' else
                             'current_forward_failed' if case in fault_kinds else 'committed')
        if case in {'postmarker-cli-recovery', 'migration68-repair-replay'}:
            test_hash = 'f' * 64
            report['test_helper_provenance'] = dict(source_sha256='e' * 64, test_copy_sha256=test_hash,
                rebound_constants=['PUBLISHED_SCHEMA65_TO201_COMMIT', 'PUBLISHED_SCHEMA65_TO201_ASSET_SHA256'],
                scope='TEST ONLY; materialized helper copy; no production admission')
            report['recovery_cli'] = dict(argv=['/usr/bin/python3', '/var/lib/phoenix-prefix65-qa/helper.py',
                'recover-current', '--manifest', report['manifest']], returncode=0, stdout='committed\n',
                stderr='', helper_sha256=test_hash)
        if case == 'postmarker-cli-recovery':
            report['checkpoint_ledger'] = [[v, f'migration_{v}'] for v in range(1, 202) if v not in {99,154,157}]
        if case == 'migration68-repair-replay':
            report['checkpoint_ledger'] = [[v, f'migration_{v}'] for v in range(1, 68)]
            report['partial_failure'] = {'returncode': 1, 'stderr': 'Error: Serialization("migration 68 cannot decode pending commission review state for conversation fixture-review-pending-zz-malformed-65: invalid type: integer `7`, expected a string")\n', 'argv': ['candidate', '--migrate-only']}
            report['fixture_repair'] = dict(deleted_conversation='fixture-review-pending-zz-malformed-65',
                deleted_scope='fixture-review-pending-scope-zz-65', ledger_before_replay=report['checkpoint_ledger'],
                scope='TEST ONLY; explicit labeled fixture-data repair')
        if case != 'cutover':
            traffic = dict(production_listener=dict(attempts=[dict(connected=False)]),
                controlled_dependency_activation=dict(attempts=[dict(connected=True)], claim='test-only dependency activation trigger', condition_before={'condition_timestamp_monotonic': 1}, condition_after={'condition_timestamp_monotonic': 2, 'condition_result': 'no', 'conditions': '[unprintable]', 'inhibit_condition': 'ConditionPathExists=!/'}),
                unit_state=dict(service_active=False, socket_active=False, main_pid=0))
            report['checkpoint_traffic'] = traffic
            report['reboot_traffic'] = traffic
        if case in fault_kinds:
            fault_kind = fault_kinds[case]
            fault = dict(kind=fault_kind, path='/var/lib/phoenix-ide/test-fault',
                         before_sha256='a' * 64, after_sha256='b' * 64)
            if fault_kind == 'helper':
                fault['expected_sha256'] = 'a' * 64
            if fault_kind == 'lsof':
                fault.update(before_mode=0o755, after_mode=0o644, after_sha256='a' * 64)
            evidence = dict(claim='transaction-id', database_sha256='d' * 64,
                            ledger=[[65, 'create_git_repository_shadow_tables']],
                            marker_sha256='m' * 64,
                            proof_sha256={name: 'a' * 64 for name in ('migration_started', 'source.sqlite', 'source-proof.json', 'rehearsal.sqlite', 'rehearsal-proof.json')},
                            candidate_sha256='c' * 64, deployed_sha='e' * 64,
                            inhibits={'one': {'sha256': '1' * 64}, 'two': {'sha256': '2' * 64}})
            report['recovery_refusal'] = dict(
                fault=fault, result='current_forward_failed',
                diagnostic={'helper': 'controller helper checksum mismatch',
                            'config': 'protected installed configuration drift',
                            'lsof': 'required lsof executable is unavailable'}[fault_kind],
                baseline=evidence, **evidence,
                units={'service_active': False, 'socket_active': False, 'main_pid': 0},
                migration_reruns=0)
        if refusal_mutation:
            report['recovery_refusal'].update(refusal_mutation)
        if mutate:
            report.update(mutate)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'serial-normalized.log').write_text(extra + 'PHOENIX_LIFECYCLE_REPORT=' + json.dumps(report) + '\n')
            proc = subprocess.run([sys.executable, '-c', parser, tmp, case, 'c' * 40, result, 'e' * 64, 'f' * 64],
                                  capture_output=True, text=True)
            return proc.returncode, (path / 'report.json').exists()

    def test_receipts_accept_three_normal_and_three_exact_refusal_cases(self):
        cases = ('cutover', 'premarker', 'postmarker', 'postmarker-cli-recovery',
                 'migration68-repair-replay', 'postmarker-helper-tamper',
                 'postmarker-config-tamper', 'postmarker-lsof-unavailable')
        for case in cases:
            with self.subTest(case=case):
                self.assertEqual(self.run_receipt(case), (0, True))

    def test_refusal_receipts_reject_wrong_fault_or_missing_proofs(self):
        case = 'postmarker-helper-tamper'
        for refusal_mutation in (
            {'fault': {'kind': 'config'}},
            {'result': 'committed'},
            {'migration_reruns': 1},
            {'units': {'service_active': True, 'socket_active': False, 'main_pid': 0}},
            {'claim': ''},
            {'diagnostic': 'unrelated error'},
            {'proof_sha256': {'source-proof.json': 'a' * 64}},
            {'database_sha256': 'changed'},
            {'inhibits': {}},
            {'candidate_sha256': 'changed'},
        ):
            code, emitted = self.run_receipt(case, refusal_mutation=refusal_mutation)
            with self.subTest(refusal_mutation=refusal_mutation):
                self.assertNotEqual(code, 0)
                self.assertFalse(emitted)

    def test_new_case_receipts_reject_bad_cli_provenance_partial_ledger_and_traffic(self):
        for case, mutation in (
            ('migration68-repair-replay', {'partial_failure': {'returncode': 1, 'stderr': 'migration68 malformed PR review', 'argv': ['candidate', '--migrate-only']}}),
            ('migration68-repair-replay', {'partial_failure': {'returncode': 0, 'stderr': 'migration 68 cannot decode pending commission review state for conversation fixture-review-pending-zz-malformed-65', 'argv': ['candidate', '--migrate-only']}}),
            ('postmarker-cli-recovery', {'recovery_cli': {'returncode': 1}}),
            ('postmarker-cli-recovery', {'test_helper_provenance': {'source_sha256': '0' * 64}}),
            ('postmarker-cli-recovery', {'test_helper_provenance': {'test_copy_sha256': '0' * 64}}),
            ('migration68-repair-replay', {'checkpoint_ledger': [[65, 'wrong'], [66, 'wrong'], [68, 'wrong']]}),
            ('migration68-repair-replay', {'fixture_repair': {'deleted_scope': 'unrelated'}}),
            ('postmarker-cli-recovery', {'checkpoint_traffic': {'production_listener': {'attempts': [{'connected': True}]}}}),
        ):
            code, emitted = self.run_receipt(case, mutate=mutation)
            with self.subTest(case=case, mutation=mutation):
                self.assertNotEqual(code, 0)
                self.assertFalse(emitted)

    def test_refusal_receipts_require_fenced_traffic_at_both_boundaries(self):
        for case in ('postmarker-helper-tamper', 'postmarker-config-tamper',
                     'postmarker-lsof-unavailable'):
            for boundary in ('checkpoint_traffic', 'reboot_traffic'):
                valid = dict(
                    production_listener=dict(attempts=[dict(connected=False)]),
                    controlled_dependency_activation=dict(
                        attempts=[dict(connected=True)], claim='test-only trigger',
                        condition_before=dict(condition_timestamp_monotonic=1),
                        condition_after=dict(condition_timestamp_monotonic=2,
                                             condition_result='no',
                                             inhibit_condition='ConditionPathExists=!/')),
                    unit_state=dict(service_active=False, socket_active=False, main_pid=0))
                variants = (
                    None,
                    {**valid, 'production_listener': dict(attempts=[dict(connected=True)])},
                    {**valid, 'controlled_dependency_activation': {
                        **valid['controlled_dependency_activation'],
                        'condition_before': dict(condition_timestamp_monotonic=2)}},
                    {**valid, 'unit_state': dict(service_active=True, socket_active=False, main_pid=17)},
                )
                self.assertEqual(self.run_receipt(case, mutate={boundary: valid}), (0, True))
                for traffic in variants:
                    with self.subTest(case=case, boundary=boundary, traffic=traffic):
                        code, emitted = self.run_receipt(case, mutate={boundary: traffic})
                        self.assertNotEqual(code, 0)
                        self.assertFalse(emitted)

    def test_receipts_reject_timeout_failure_wrong_identity_and_fake_reboot(self):
        for kwargs in (dict(result='124'), dict(mutate=dict(phase='failed')),
                       dict(mutate=dict(controller_commit='d' * 40)),
                       dict(case='premarker', mutate=dict(final_boot_id='first')),
                       dict(case='postmarker', mutate=dict(final_boot_id='first')),
                       dict(extra='PHOENIX_EXPORT_FAILURE=bootstrap\n'),
                       dict(mutate=dict(result='unknown'))):
            with self.subTest(kwargs=kwargs):
                code, emitted = self.run_receipt(**kwargs)
                self.assertNotEqual(code, 0)
                self.assertFalse(emitted)


if __name__ == '__main__':
    unittest.main()
