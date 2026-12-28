import shutil
import subprocess
import sys
import tomllib
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parents[2]


class ClientSuiteTests(unittest.TestCase):
    def test_client_suite(self):
        self.assertIsNotNone(shutil.which('openssl'), 'openssl is required for the client TLS tests')
        script = (ROOT / 'phoenix-client.py').read_text()
        metadata = script.split('# /// script\n', 1)[1].split('# ///', 1)[0]
        config = tomllib.loads('\n'.join(line.removeprefix('# ') for line in metadata.splitlines()))
        command = ['uv', 'run', '--no-project', '--python', sys.executable]
        for dependency in config['dependencies']:
            command.extend(['--with', dependency])
        command.extend(['python', str(ROOT / 'tests/test_phoenix_client.py'), '-v'])
        result = subprocess.run(command, cwd=ROOT, text=True, capture_output=True, timeout=120)
        output = result.stdout + result.stderr
        self.assertEqual(result.returncode, 0, output)
        self.assertRegex(output, r'test_ca_name_constraints_are_enforced .* \.\.\. ok')
        self.assertRegex(output, r'test_mixed_ip_sans_under_name_constrained_ca .* \.\.\. ok')
        self.assertRegex(output, r'test_missing_or_stale_port_records_never_trigger_connections .* \.\.\. ok')
        self.assertRegex(output, r'test_default_system_trust_is_shared_by_http_and_sse .* \.\.\. ok')


if __name__ == '__main__':
    unittest.main()
