"""Offline candidate admission tests: synthetic files, no executable invocation."""
from contextlib import closing, redirect_stdout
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

    def prepare(self):
        (self.candidate / "manifest.json").write_text(json.dumps(self.manifest))
        (self.inputs / "manifest.json").write_text(json.dumps(self.exported))
        candidate_validate.prepare(self.candidate, self.inputs, self.output)

    def rejected(self, message):
        with self.assertRaisesRegex(RuntimeError, message):
            self.prepare()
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
        self.rehearse.registry.assert_called_once_with("HEAD")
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
        self.validate.assert_called_once_with(self.database, self.metadata)
        self.assertEqual(self.run.call_args_list[0].args[0], [str(self.binary), "--build-identity"])
        self.assertEqual(self.run.call_args_list[1].args[0], [str(self.binary), "--migrate-only"])
        self.assertTrue(self.run.call_args_list[0].kwargs["check"])
        self.assertFalse(self.run.call_args_list[1].kwargs["check"])
        lines = self.stdout.getvalue().splitlines()
        report = json.loads(next(line.split("=", 1)[1] for line in lines
                                 if line.startswith("CANDIDATE_SEMANTIC_REPORT=")))
        self.assertEqual(report["identity"], self.identity)
        self.assertEqual(report["binary_sha256"], sha256(self.binary))
        self.assertEqual(lines[-1], "BASELINE_CANDIDATE_MIGRATION=VERIFIED")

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

    def test_rejects_semantic_failure_after_zero_exit(self):
        self.validate.side_effect = RuntimeError("complete ledger mismatch")
        with self.assertRaisesRegex(RuntimeError, "complete ledger mismatch"):
            self.guest()
        self.validate.assert_called_once_with(self.database, self.metadata)
        self.assertIn("candidate_migration_exit=0", self.stdout.getvalue())
        self.assertNotIn("BASELINE_CANDIDATE_MIGRATION=VERIFIED", self.stdout.getvalue())
        self.assertNotIn("CANDIDATE_SEMANTIC_REPORT=", self.stdout.getvalue())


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
