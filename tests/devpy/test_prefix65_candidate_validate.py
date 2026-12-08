"""Offline candidate admission tests: synthetic files, no executable invocation."""
from contextlib import closing, redirect_stdout
import base64
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


FIXTURES = Path(__file__).resolve().parents[2] / "docs/qa/systemd-prefix65-to201"
spec = importlib.util.spec_from_file_location(
    "prefix65_candidate_validate", FIXTURES / "guest_candidate_validate.py"
)
candidate_validate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(candidate_validate)


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class CandidatePrepareTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.candidate = self.root / "candidate"
        self.inputs = self.root / "inputs"
        self.candidate.mkdir()
        self.inputs.mkdir()
        self.output = self.root / "metadata.json"
        self.head = "a" * 40
        self.identity = {"version": "0.1.0-test", "git_sha": self.head}
        self.ledger = [(v, f"migration_{v}") for v in range(1, 202)
                       if v not in {99, 154, 157}]
        self.binary = self.candidate / candidate_validate.ASSET
        self.binary.write_bytes(b"test-only candidate; never executable")
        self.database = self.inputs / "schema65.sqlite"
        with closing(sqlite3.connect(self.database)) as db:
            db.execute("CREATE TABLE _migrations(version INTEGER, name TEXT)")
            db.executemany("INSERT INTO _migrations VALUES (?, ?)", self.ledger[:65])
            db.commit()
        self.manifest = {
            "source_sha": self.head, "source_clean": True,
            "target": candidate_validate.TARGET, "build_identity": self.identity.copy(),
            "sha256": {candidate_validate.ASSET: sha256(self.binary)},
        }
        self.exported = {
            "format": "phoenix-prefix65-guest-input-v1", "synthetic_fixture": True,
            "database": {
                "file": "schema65.sqlite", "sha256": sha256(self.database),
                "ledger": [{"version": v, "name": n} for v, n in self.ledger[:65]],
            },
        }
        self.rehearse = SimpleNamespace(
            registry=Mock(return_value=(self.ledger, "registry-source-hash")),
            EXPECTED_FIXTURE={"conversation_id": "synthetic-conversation"},
        )
        mock = patch.dict("sys.modules", {"rehearse": self.rehearse})
        mock.start()
        self.addCleanup(mock.stop)
        mock = patch.object(candidate_validate.subprocess, "check_output", side_effect=[
            self.head + "\n", 'version = "0.1.0-test"\n',
        ])
        self.git = mock.start()
        self.addCleanup(mock.stop)

    def prepare(self, **kwargs):
        (self.candidate / "manifest.json").write_text(json.dumps(self.manifest))
        (self.inputs / "manifest.json").write_text(json.dumps(self.exported))
        candidate_validate.prepare(self.candidate, self.inputs, self.output, **kwargs)

    def rejected(self, message, **kwargs):
        with self.assertRaisesRegex(RuntimeError, message):
            self.prepare(**kwargs)
        self.assertFalse(self.output.exists())

    def test_prepares_metadata_from_exact_candidate_and_prefix(self):
        self.prepare()
        self.assertEqual(json.loads(self.output.read_text()), {
            "identity": self.identity, "target": candidate_validate.TARGET,
            "binary_sha256": sha256(self.binary),
            "registry_source_sha256": "registry-source-hash",
            "ledger": [list(row) for row in self.ledger],
            "database_sha256": sha256(self.database),
            "fixture": self.rehearse.EXPECTED_FIXTURE,
        })
        self.rehearse.registry.assert_called_once_with("HEAD", expected_tip=201)
        self.assertEqual(self.git.call_args_list[0].args[0], ["git", "rev-parse", "HEAD"])
        self.assertEqual(self.git.call_args_list[1].args[0],
                         ["git", "show", "HEAD:crates/phoenix-ide/Cargo.toml"])

    def test_rejects_source_sha_mismatch(self):
        self.manifest["source_sha"] = "b" * 40
        self.rejected("source_sha differs")

    def test_rejects_dirty_or_nonboolean_clean_claim(self):
        for value in (False, 1, "true", None):
            with self.subTest(value=value):
                self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                self.manifest["source_clean"] = value
                self.rejected("source was not clean")

    def test_rejects_non_full_checkout_sha(self):
        self.git.side_effect = [self.head[:12]]
        self.rejected("HEAD is not a full SHA")

    def test_rejects_missing_source_version(self):
        self.git.side_effect = [self.head, '[package]\nname = "phoenix-ide"\n']
        self.rejected("missing source package version")

    def test_rejects_wrong_target(self):
        self.manifest["target"] = "aarch64-unknown-linux-musl"
        self.rejected("candidate target mismatch")

    def test_rejects_wrong_or_missing_build_identity_fields(self):
        for field, value in (("version", "different"), ("git_sha", self.head[:12]),
                             ("version", None), ("git_sha", None)):
            with self.subTest(field=field, value=value):
                self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                self.manifest["build_identity"] = self.identity.copy()
                if value is None:
                    del self.manifest["build_identity"][field]
                else:
                    self.manifest["build_identity"][field] = value
                self.rejected("identity differs from full source SHA/version")

    def test_rejects_extra_or_wrong_type_source_identity(self):
        for identity in ({**self.identity, "extra": {"nested": True}},
                         {**self.identity, "version": True}, {**self.identity, "git_sha": 1}):
            with self.subTest(identity=identity):
                self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                self.manifest["build_identity"] = identity
                self.rejected("identity differs from full source SHA/version")

    def test_rejects_candidate_hash_mismatch(self):
        self.binary.write_bytes(b"tampered candidate")
        self.rejected("candidate binary hash mismatch")

    def test_rejects_registry_interval_changes(self):
        for ledger in (self.ledger[:-1], self.ledger + [(202, "migration_202")],
                       sorted(self.ledger + [(99, "migration_99")]),
                       self.ledger[1:]):
            with self.subTest(versions=[v for v, _ in ledger]):
                self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                self.rehearse.registry.return_value = (ledger, "registry-source-hash")
                self.rejected("exceeds the admitted migration interval")

    def test_explicit_fixed_tips_bind_the_whole_ledger_and_source_hash(self):
        for tip in (201, 202):
            with self.subTest(tip=tip):
                self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                ledger = self.ledger + ([(202, "migration_202")] if tip == 202 else [])
                source_hash = f"complete-registry-source-hash-{tip}"
                self.rehearse.registry.return_value = (ledger, source_hash)
                self.prepare(expected_tip=tip)
                self.rehearse.registry.assert_called_with("HEAD", expected_tip=tip)
                metadata = json.loads(self.output.read_text())
                self.assertEqual(metadata["ledger"], [list(row) for row in ledger])
                self.assertEqual(metadata["registry_source_sha256"], source_hash)

    def test_second_assertion_rejects_wrong_tips_gaps_duplicates_and_order(self):
        for tip in (201, 202):
            exact = self.ledger + ([(202, "migration_202")] if tip == 202 else [])
            malformed = [exact[:-1], exact + [(tip + 1, "unexpected")],
                         exact + [exact[-1]], exact[1:],
                         [row for row in exact if row[0] != 100],
                         exact[:1] + [exact[2], exact[1]] + exact[3:]]
            malformed.extend(sorted(exact + [(gap, "unexpected")]) for gap in (99, 154, 157))
            for ledger in malformed:
                with self.subTest(tip=tip, versions=[v for v, _ in ledger]):
                    self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                    self.rehearse.registry.return_value = (ledger, "registry-source-hash")
                    self.rejected("exceeds the admitted migration interval", expected_tip=tip)

    def test_refuses_nonfixed_tips_before_source_or_binary_access(self):
        for tip in (65, 200, 203, 0, -1, "202", True, None):
            with self.subTest(tip=tip):
                self.rejected("fixed 201 or 202 contract", expected_tip=tip)
                self.git.assert_not_called()
                self.rehearse.registry.assert_not_called()

    def test_rejects_wrong_export_manifest_format_or_synthetic_claim(self):
        for field, value in (("format", "other-format"), ("synthetic_fixture", False),
                             ("synthetic_fixture", 1)):
            with self.subTest(field=field, value=value):
                self.git.side_effect = [self.head, 'version = "0.1.0-test"']
                self.exported.update(format="phoenix-prefix65-guest-input-v1", synthetic_fixture=True)
                self.exported[field] = value
                self.rejected("expected exported synthetic guest input")

    def test_rejects_wrong_database_filename(self):
        self.exported["database"]["file"] = "../other.sqlite"
        self.rejected("unexpected input database filename")

    def test_rejects_database_hash_mismatch(self):
        self.exported["database"]["sha256"] = "0" * 64
        self.rejected("exported database hash mismatch")

    def test_rejects_manifest_prefix_with_wrong_migration_name(self):
        self.exported["database"]["ledger"][0]["name"] = "wrong-name"
        self.rejected("input manifest is not the exact schema-65 prefix")

    def test_rejects_database_prefix_even_with_matching_hash(self):
        with closing(sqlite3.connect(self.database)) as db:
            db.execute("UPDATE _migrations SET name='wrong-name' WHERE version=65")
            db.commit()
        self.exported["database"]["sha256"] = sha256(self.database)
        self.rejected("input database is not the exact schema-65 prefix")


class CandidateRecipeTests(unittest.TestCase):
    def test_prepare_cli_defaults_to_frozen201_and_accepts_only_fixed_tips(self):
        for option, tip in (([], 201), (["--expected-tip", "201"], 201),
                            (["--expected-tip", "202"], 202)):
            with self.subTest(option=option), patch.object(candidate_validate, "prepare") as prepare:
                candidate_validate.main(["prepare", "candidate", "inputs", "output", *option])
                prepare.assert_called_once_with(Path("candidate").resolve(), Path("inputs").resolve(),
                                                Path("output").resolve(), expected_tip=tip)
        for invalid in ("200", "203", "HEAD", "", "0202.0"):
            with self.subTest(invalid=invalid), patch.object(candidate_validate, "prepare") as prepare:
                with self.assertRaises(SystemExit), patch("sys.stderr", io.StringIO()):
                    candidate_validate.main(["prepare", "candidate", "inputs", "output",
                                             "--expected-tip", invalid])
                prepare.assert_not_called()

    def test_guest_cli_does_not_offer_source_contract_override(self):
        with patch.object(candidate_validate, "guest") as guest:
            candidate_validate.main(["guest", "metadata", "database"])
            guest.assert_called_once_with(Path("metadata"), Path("database"), report_output=None)
            guest.reset_mock()
            with self.assertRaises(SystemExit), patch("sys.stderr", io.StringIO()):
                candidate_validate.main(["guest", "metadata", "database", "--expected-tip", "202"])
            guest.assert_not_called()

    def test_shell_env_contract_is_fixed_and_passed_to_prepare(self):
        script = (FIXTURES / "kvm_cpu_probe.sh").read_text()
        self.assertIn('expected_tip=${PHOENIX_BASELINE_EXPECTED_TIP-201}', script)
        self.assertIn('201|202) ;;', script)
        self.assertIn('guest_candidate_validate.py" prepare "$candidate_dir" "$input_dir" '
                      '"$tmp/candidate-metadata.json" --expected-tip "$expected_tip"', script)
        # No arguments: even a valid tip cannot get past usage to provisioning.
        for value in (None, "201", "202", "", "203", "HEAD", "201 202"):
            with self.subTest(value=value):
                env = os.environ.copy()
                env.pop("PHOENIX_BASELINE_EXPECTED_TIP", None)
                if value is not None:
                    env["PHOENIX_BASELINE_EXPECTED_TIP"] = value
                result = subprocess.run(["bash", str(FIXTURES / "kvm_cpu_probe.sh")],
                                        env=env, capture_output=True, text=True, timeout=5)
                self.assertEqual(result.returncode, 2)
                self.assertEqual("PHOENIX_BASELINE_EXPECTED_TIP must be 201 or 202" in result.stderr,
                                 value not in (None, "201", "202"))

    def test_workflow_explicitly_selects_current_source202_only_for_probe(self):
        workflow = (FIXTURES.parents[2] / ".github/workflows/qualify-linux-baseline.yml").read_text()
        self.assertEqual(workflow.count("PHOENIX_BASELINE_EXPECTED_TIP:"), 1)
        probe = workflow.split("- name: Verify baseline candidate migration", 1)[1].split("- name:", 1)[0]
        self.assertIn("PHOENIX_BASELINE_EXPECTED_TIP: '202'", probe)
        self.assertIn("kvm_cpu_probe.sh", probe)


class CandidateGuestTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.binary = self.root / candidate_validate.ASSET
        self.binary.write_bytes(b"test-only candidate; never executable")
        self.database = self.root / "schema65.sqlite"
        self.database.write_bytes(b"test-only database for guest control-flow tests")
        self.path = self.root / "metadata.json"
        self.identity = {"version": "0.1.0-test", "git_sha": "a" * 40}
        self.metadata = {
            "identity": self.identity, "target": candidate_validate.TARGET,
            "binary_sha256": sha256(self.binary), "database_sha256": sha256(self.database),
            "registry_source_sha256": "registry-source-hash", "ledger": [], "fixture": {},
        }
        mock = patch.object(candidate_validate.subprocess, "run", side_effect=[
            subprocess.CompletedProcess([], 0, stdout=json.dumps(self.identity)),
            subprocess.CompletedProcess([], 0),
            subprocess.CompletedProcess([], 0),
        ])
        self.run = mock.start()
        self.addCleanup(mock.stop)
        mock = patch.object(candidate_validate, "validate", return_value={"complete_ledger": []})
        self.validate = mock.start()
        self.addCleanup(mock.stop)
        mock = patch.dict(os.environ, {"PHOENIX_DB_PATH": str(self.database)}, clear=True)
        mock.start()
        self.addCleanup(mock.stop)
        self.stdout = io.StringIO()

    def guest(self):
        self.path.write_text(json.dumps(self.metadata))
        with redirect_stdout(self.stdout):
            candidate_validate.guest(self.path, self.database)

    def rejected(self, message):
        with self.assertRaisesRegex(RuntimeError, message):
            self.guest()
        self.validate.assert_not_called()
        self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())
        self.assertNotIn("CANDIDATE_SEMANTIC_REPORT=", self.stdout.getvalue())

    def test_success_requires_identity_migration_and_semantics(self):
        self.guest()
        self.assertEqual(self.validate.call_count, 2)
        for invocation in self.validate.call_args_list:
            self.assertEqual(invocation.args, (self.database, self.metadata))
        self.assertEqual(self.run.call_count, 3)
        self.assertEqual(self.run.call_args_list[0].args[0], [str(self.binary), "--build-identity"])
        self.assertEqual(self.run.call_args_list[1].args[0], [str(self.binary), "--migrate-only"])
        self.assertTrue(self.run.call_args_list[0].kwargs["check"])
        self.assertFalse(self.run.call_args_list[1].kwargs["check"])
        self.assertEqual(self.run.call_args_list[2], self.run.call_args_list[1])
        self.assertEqual(self.run.call_args_list[2].kwargs["timeout"], 180)
        lines = self.stdout.getvalue().splitlines()
        report = json.loads(next(line.split("=", 1)[1] for line in lines
                                 if line.startswith("CANDIDATE_SEMANTIC_REPORT=")))
        self.assertEqual(report["identity"], self.identity)
        self.assertEqual(report["binary_sha256"], sha256(self.binary))
        self.assertEqual(report["second_migration_exit"], 0)
        self.assertEqual(report["second_semantic_comparison"], "unchanged")
        self.assertIn("not all-table byte equality", report["scope"])
        self.assertEqual(lines[-1], "BASELINE_CANDIDATE_MIGRATION=VERIFIED")

    def test_guest_writes_framed_report_to_isolated_output_before_success(self):
        receipt = self.root / "receipt.frame"
        self.path.write_text(json.dumps(self.metadata))
        with redirect_stdout(self.stdout):
            candidate_validate.guest(self.path, self.database, report_output=receipt)
        report = json.loads(next(line.split("=", 1)[1] for line in self.stdout.getvalue().splitlines()
                                 if line.startswith("CANDIDATE_SEMANTIC_REPORT=")))
        self.assertEqual(receipt.read_bytes(), candidate_validate.encode_report(report))
        self.assertTrue(self.stdout.getvalue().endswith("BASELINE_CANDIDATE_MIGRATION=VERIFIED\n"))

    def test_export_failure_does_not_emit_verified_marker(self):
        self.path.write_text(json.dumps(self.metadata))
        with redirect_stdout(self.stdout), self.assertRaises(OSError):
            candidate_validate.guest(self.path, self.database, report_output=self.root / "missing" / "receipt")
        self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())

    def test_rejects_target_before_running_candidate(self):
        self.metadata["target"] = "aarch64-unknown-linux-musl"
        self.rejected("guest target metadata mismatch")
        self.run.assert_not_called()

    def test_rejects_candidate_hash_before_running_candidate(self):
        self.binary.write_bytes(b"tampered")
        self.rejected("guest candidate hash mismatch")
        self.run.assert_not_called()

    def test_rejects_fresh_database_hash_before_running_candidate(self):
        self.database.write_bytes(b"tampered")
        self.rejected("guest fresh database hash mismatch")
        self.run.assert_not_called()

    def test_rejects_identity_mismatch_before_migration(self):
        self.run.side_effect = [subprocess.CompletedProcess([], 0, stdout=json.dumps({
            **self.identity, "git_sha": "b" * 40,
        }))]
        self.rejected("guest candidate identity mismatch")
        self.assertEqual(self.run.call_count, 1)

    def test_rejects_extra_or_wrong_type_candidate_identity_before_migration(self):
        for identity in ({**self.identity, "extra": {"nested": "unexpected"}},
                         {**self.identity, "version": True}, {**self.identity, "git_sha": 1}):
            with self.subTest(identity=identity):
                self.run.reset_mock()
                self.run.side_effect = [subprocess.CompletedProcess([], 0, stdout=json.dumps(identity))]
                self.rejected("guest candidate identity mismatch")
                self.assertEqual(self.run.call_count, 1)

    def test_rejects_bad_metadata_identity_before_candidate_invocation(self):
        for identity in ({**self.identity, "extra": {}}, {"version": True, "git_sha": True}, {}):
            with self.subTest(identity=identity):
                self.metadata["identity"] = identity
                self.rejected("metadata identity schema mismatch")
                self.run.assert_not_called()

    def test_rejects_nonfinite_literal_candidate_identity(self):
        for literal in ("NaN", "Infinity", "-Infinity"):
            with self.subTest(literal=literal):
                raw = json.dumps(self.identity)[:-1] + ', "extra": ' + literal + '}'
                self.run.reset_mock()
                self.run.side_effect = [subprocess.CompletedProcess([], 0, stdout=raw)]
                with self.assertRaisesRegex(ValueError, "nonfinite JSON constant"):
                    self.guest()
                self.assertEqual(self.run.call_count, 1)
                self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())
                self.validate.assert_not_called()

    def test_rejects_database_environment_mismatch_before_migration(self):
        with patch.dict(os.environ, {"PHOENIX_DB_PATH": str(self.root / "other.sqlite")}):
            self.rejected("candidate database environment mismatch")
        self.assertEqual(self.run.call_count, 1)

    def test_rejects_nonzero_and_signal_migration_returncodes(self):
        for code in (1, 132, -4):
            with self.subTest(returncode=code):
                self.run.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=json.dumps(self.identity)),
                    subprocess.CompletedProcess([], code),
                ]
                self.rejected("migrate-only did not actually exit zero")
                self.assertIn(f"candidate_migration_exit={code}", self.stdout.getvalue())

    def test_rejects_nonzero_and_signal_second_migration_returncodes(self):
        for code in (1, 132, -4):
            with self.subTest(returncode=code):
                self.stdout = io.StringIO()
                self.validate.reset_mock()
                self.run.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=json.dumps(self.identity)),
                    subprocess.CompletedProcess([], 0),
                    subprocess.CompletedProcess([], code),
                ]
                with self.assertRaisesRegex(RuntimeError, "second migrate-only did not actually exit zero"):
                    self.guest()
                self.validate.assert_called_once_with(self.database, self.metadata)
                self.assertIn(f"candidate_second_migration_exit={code}", self.stdout.getvalue())
                self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())
                self.assertNotIn("CANDIDATE_SEMANTIC_REPORT=", self.stdout.getvalue())

    def test_rejects_second_semantic_difference_or_validation_failure(self):
        for second in ({"complete_ledger": [[1, "changed"]]}, RuntimeError("second integrity_check failed")):
            with self.subTest(second=second):
                self.stdout = io.StringIO()
                self.run.side_effect = [
                    subprocess.CompletedProcess([], 0, stdout=json.dumps(self.identity)),
                    subprocess.CompletedProcess([], 0),
                    subprocess.CompletedProcess([], 0),
                ]
                self.validate.side_effect = [{"complete_ledger": []}, second]
                with self.assertRaisesRegex(RuntimeError, "semantic report changed|second integrity_check failed"):
                    self.guest()
                self.assertIn("candidate_second_migration_exit=0", self.stdout.getvalue())
                self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())
                self.assertNotIn("CANDIDATE_SEMANTIC_REPORT=", self.stdout.getvalue())

    def test_rejects_semantic_failure_after_zero_exit(self):
        self.validate.side_effect = RuntimeError("complete ledger mismatch")
        with self.assertRaisesRegex(RuntimeError, "complete ledger mismatch"):
            self.guest()
        self.validate.assert_called_once_with(self.database, self.metadata)
        self.assertIn("candidate_migration_exit=0", self.stdout.getvalue())
        self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())
        self.assertNotIn("CANDIDATE_SEMANTIC_REPORT=", self.stdout.getvalue())


class CandidateReportExportTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.receipt = self.root / "receipt.frame"
        self.metadata_path = self.root / "metadata.json"
        self.output = self.root / "candidate-semantic-report.txt"
        self.metadata = {
            "identity": {"version": "0.1.0-test", "git_sha": "a" * 40},
            "binary_sha256": "b" * 64, "registry_source_sha256": "c" * 64,
            "ledger": [[i, f"migration_{i}"] for i in range(1, 203) if i not in (99, 154, 157)],
        }
        self.metadata_path.write_text(json.dumps(self.metadata))
        self.report = {
            "identity": self.metadata["identity"], "binary_sha256": "b" * 64,
            "registry_source_sha256": "c" * 64, "complete_ledger": self.metadata["ledger"],
            "integrity_check": "ok", "foreign_key_check": [], "ordinary_fixture_rows": "verified",
            "historical_rows": "verified", "close_rows": "verified", "scope": candidate_validate.REPORT_SCOPE,
            "second_migration_exit": 0, "second_semantic_comparison": "unchanged",
        }

    def export(self, frame):
        self.receipt.write_bytes(frame)
        candidate_validate.main(["export-report", str(self.receipt), str(self.metadata_path), str(self.output)])

    def test_shutdown_interleaving_cannot_corrupt_isolated_canonical_receipt(self):
        legacy = "CANDIDATE_SEMANTIC_REPORT=" + json.dumps(self.report, sort_keys=True)
        console = legacy[:4096] + "[  OK  ] Stopped target Cloud-init target.\n" + legacy[4096:] + "\n"
        (self.root / "serial.log").write_text(console)
        with self.assertRaises(json.JSONDecodeError):
            json.loads(console.splitlines()[0].split("=", 1)[1])
        self.export(candidate_validate.encode_report(self.report))
        self.assertEqual(self.output.read_text(), legacy + "\n")
        script = (FIXTURES / "kvm_cpu_probe.sh").read_text()
        self.assertIn('--report-output /dev/virtio-ports/phoenix.qa', script)
        self.assertIn('-device virtserialport,chardev=qa,name=phoenix.qa', script)
        self.assertIn('"${candidate_channel[@]}"', script)
        self.assertIn('guest_candidate_validate.py" export-report', script)
        self.assertNotIn("grep '^CANDIDATE_SEMANTIC_REPORT='", script)

    def test_rejects_missing_truncated_corrupt_duplicate_or_interleaved_frames(self):
        frame = candidate_validate.encode_report(self.report)
        header, body = frame.split(b"=", 1)
        size, digest, encoded = body.split(b":", 2)
        bad = [b"", frame[:-1], frame[:100], frame + frame,
               frame[:300] + b"[ OK ] Powering off\n" + frame[300:],
               header + b"=" + str(int(size) + 1).encode() + b":" + digest + b":" + encoded,
               header + b"=" + size + b":" + b"0" * 64 + b":" + encoded,
               header + b"=" + size + b":" + digest + b":!!!!\n",
               b"X" * (2 * candidate_validate.MAX_REPORT_BYTES + 2)]
        for value in bad:
            with self.subTest(frame=value[:100]):
                with self.assertRaises((RuntimeError, ValueError)):
                    self.export(value)
                self.assertFalse(self.output.exists())
        self.receipt.unlink()
        with self.assertRaises(FileNotFoundError):
            candidate_validate.export_report(self.receipt, self.metadata_path, self.output)
        self.assertFalse(self.output.exists())

    def test_rejects_every_missing_or_wrong_schema_field_even_with_valid_hash(self):
        wrong = {
            "identity": {"version": "wrong", "git_sha": "a" * 40}, "binary_sha256": "d" * 64,
            "registry_source_sha256": "d" * 64, "complete_ledger": self.metadata["ledger"][:-1],
            "integrity_check": "failed", "foreign_key_check": [["bad"]], "ordinary_fixture_rows": None,
            "historical_rows": False, "close_rows": "unverified", "scope": "server qualified",
            "second_migration_exit": 1, "second_semantic_comparison": "changed",
        }
        for key in self.report:
            for value in ("missing", "wrong"):
                with self.subTest(key=key, mutation=value):
                    report = self.report.copy()
                    if value == "missing":
                        del report[key]
                    else:
                        report[key] = wrong[key]
                    with self.assertRaises(RuntimeError):
                        self.export(candidate_validate.encode_report(report))
                    self.assertFalse(self.output.exists())
        for report in ([], {**self.report, "unexpected": True},
                       {**self.report, "complete_ledger": [[True, "migration_1"], *self.metadata["ledger"][1:]]}):
            with self.subTest(report=report):
                with self.assertRaises(RuntimeError):
                    self.export(candidate_validate.encode_report(report))
                self.assertFalse(self.output.exists())

    def test_rejects_extra_nested_identity_even_when_metadata_agrees(self):
        for identity in ({**self.metadata["identity"], "extra": {"nested": True}},
                         {"version": True, "git_sha": True}):
            with self.subTest(identity=identity):
                self.report["identity"] = identity
                self.metadata["identity"] = identity
                self.metadata_path.write_text(json.dumps(self.metadata))
                with self.assertRaisesRegex(RuntimeError, "identity schema mismatch"):
                    self.export(candidate_validate.encode_report(self.report))
                self.assertFalse(self.output.exists())

    def test_rejects_nonfinite_encoder_values_and_literal_injection_with_valid_hash(self):
        for value in (float("nan"), float("inf"), -float("inf")):
            with self.subTest(value=value):
                report = {**self.report, "identity": {**self.report["identity"], "extra": {"nested": value}}}
                with self.assertRaises(ValueError):
                    candidate_validate.encode_report(report)
        for literal in (b"NaN", b"Infinity", b"-Infinity"):
            for target in ("extra_identity", "second_migration_exit"):
                with self.subTest(literal=literal, target=target):
                    if target == "extra_identity":
                        report = {**self.report, "identity": {**self.report["identity"], "extra": "INJECT"}}
                    else:
                        report = {**self.report, "second_migration_exit": "INJECT"}
                    payload = json.dumps(report, sort_keys=True, separators=(",", ":")).encode().replace(b'"INJECT"', literal)
                    frame = (candidate_validate.REPORT_PREFIX + str(len(payload)).encode() + b":"
                             + hashlib.sha256(payload).hexdigest().encode() + b":"
                             + base64.b64encode(payload) + b"\n")
                    with self.assertRaisesRegex(ValueError, "nonfinite JSON constant"):
                        self.export(frame)
                    self.assertFalse(self.output.exists())

    def test_encoder_rejects_oversized_report(self):
        with self.assertRaisesRegex(RuntimeError, "exceeds bound"):
            candidate_validate.encode_report({"oversized": "x" * candidate_validate.MAX_REPORT_BYTES})


class CandidateSemanticLedgerTests(unittest.TestCase):
    def test_rejects_bad_complete_ledger_before_fixture_checks(self):
        expected = [(1, "first"), (2, "second")]
        bad_ledgers = (expected[:-1], expected + [(3, "extra")],
                       [(1, "first"), (2, "wrong-name")],
                       [(1, "first"), (3, "second")])
        with tempfile.TemporaryDirectory() as temporary:
            database = Path(temporary) / "fixture.sqlite"
            for ledger in bad_ledgers:
                with self.subTest(ledger=ledger):
                    with closing(sqlite3.connect(database)) as db:
                        db.execute("DROP TABLE IF EXISTS _migrations")
                        db.execute("CREATE TABLE _migrations(version INTEGER, name TEXT)")
                        db.executemany("INSERT INTO _migrations VALUES (?, ?)", ledger)
                        db.commit()
                    historical = Mock()
                    close = Mock()
                    with patch.dict("sys.modules", {
                        "fixture65": SimpleNamespace(validate_historical_rows=historical),
                        "fixture65_close": SimpleNamespace(validate=close),
                    }):
                        with self.assertRaisesRegex(RuntimeError, "complete ledger mismatch"):
                            candidate_validate.validate(database, {"ledger": expected})
                    historical.assert_not_called()
                    close.assert_not_called()


if __name__ == "__main__":
    unittest.main()
