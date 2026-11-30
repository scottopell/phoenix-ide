"""Ordinary deploy failures stop for manual recovery without inspecting SQLite."""
import contextlib
import dataclasses
import fcntl
import importlib.util
import io
import json
import os
import plistlib
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SPEC = importlib.util.spec_from_file_location("simple_launchd_helper_test", ROOT / "scripts/launchd_deploy_helper.py")
helper = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = helper
SPEC.loader.exec_module(helper)


class ReleaseProofQualificationTests(unittest.TestCase):
    def test_only_normal_success_counts_as_a_completed_proof_witness(self):
        spec = importlib.util.spec_from_file_location(
            "proof_qualification_harness", ROOT / "tests/integration/qualify_release_helper.py",
        )
        harness = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(harness)

        class Witnesses(unittest.TestCase):
            def test_pass(self):
                pass

            @unittest.skip("deliberately missing witness")
            def test_skip(self):
                self.fail()

            @unittest.expectedFailure
            def test_expected_failure(self):
                self.fail()

            def test_failure(self):
                self.fail()

            def test_subtest_failure(self):
                with self.subTest(phase="proof"):
                    self.fail()

        suite = unittest.defaultTestLoader.loadTestsFromTestCase(Witnesses)
        ids = set(harness.case_ids(suite))
        result = unittest.TextTestRunner(
            stream=io.StringIO(), resultclass=harness.ProofQualificationResult,
        ).run(suite)
        expected = {Witnesses("test_pass").id()}
        self.assertEqual(result.successful_test_ids, expected)
        self.assertEqual(len(ids), 5)
        self.assertFalse(result.wasSuccessful())


def use_portable_clone(test):
    """clonefile(2) is macOS-only; elsewhere a plain copy stands in for it."""
    if sys.platform != "darwin":
        patcher = mock.patch.object(helper, "_clonefile", side_effect=shutil.copyfile)
        patcher.start()
        test.addCleanup(patcher.stop)


class FakeLaunchctl:
    def __init__(self, manifest):
        self.manifest = manifest
        self.target = f"gui/{manifest.uid}/{manifest.label}"
        self.domain = f"gui/{manifest.uid}"
        self.pid = 41
        self.starts = []
        self.stops = 0

    def inspect(self):
        return ("running", self.pid) if self.pid is not None else ("not_loaded", None)

    def stop(self, *, expected_pid=None):
        if expected_pid is not None and self.pid != expected_pid:
            raise helper.ActivationError("recovery target changed before bootout")
        self.stops += 1
        old, self.pid = self.pid, None
        with (Path(self.manifest.candidate_binary).parent / "events").open("a") as stream:
            stream.write("stop\n")
        return old

    def run(self, command, **kwargs):
        if command[:2] == ["launchctl", "bootout"]:
            self.stop()
        return subprocess.CompletedProcess(command, 0, "", "")

    def wait(self, predicate, _deadline, _description):
        observed = self.inspect()
        if not predicate(*observed):
            raise AssertionError(f"unexpected launchd state: {observed}")
        return observed

    def start(self, old_pid, *, plist_path=None):
        self.starts.append(plist_path)
        self.pid = 99
        with (Path(self.manifest.candidate_binary).parent / "events").open("a") as stream:
            stream.write("start\n")
        return self.pid


class SQLiteUriPathTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="phoenix-sqlite-uri-")
        use_portable_clone(self)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.parent = self.root / "parent # ? % \x01"
        self.parent.mkdir()
        self.database = self.parent / "real # ? % \x02.sqlite"
        with contextlib.closing(sqlite3.connect(self.database)) as connection, connection:
            connection.execute("CREATE TABLE entries(value TEXT NOT NULL)")
            connection.executemany("INSERT INTO entries VALUES (?)", [("one",), ("two %?#",)])
        self.expected = [("one",), ("two %?#",)]

    def test_database_size_connection_closes_after_success(self):
        connection = mock.Mock()
        connection.execute.return_value.fetchone.side_effect = [(3,), (4096,)]
        with mock.patch.object(sqlite3, "connect", return_value=connection):
            self.assertEqual(helper._database_size_bytes(str(self.database)), 3 * 4096)
        connection.close.assert_called_once_with()

    def test_database_size_connection_closes_after_sqlite_error(self):
        connection = mock.Mock()
        connection.execute.side_effect = sqlite3.OperationalError("database unavailable")
        with mock.patch.object(sqlite3, "connect", return_value=connection):
            with self.assertRaisesRegex(helper.ActivationError, "cannot inspect production database capacity"):
                helper._database_size_bytes(str(self.database))
        connection.close.assert_called_once_with()

    def test_capacity_and_clone_use_actual_special_character_source(self):
        before = set(self.parent.iterdir())
        with contextlib.closing(sqlite3.connect(self.database)) as connection:
            expected_size = connection.execute("PRAGMA page_count").fetchone()[0] * connection.execute("PRAGMA page_size").fetchone()[0]
        self.assertEqual(helper._database_size_bytes(str(self.database)), expected_size)
        with mock.patch.object(helper.shutil, "disk_usage", return_value=type("Usage", (), {"free": 1 << 30})()):
            self.assertEqual(helper._preflight_backup_capacity(str(self.database), self.root), expected_size + 16 * 1024 * 1024)
        with helper.sqlite_writer_guard(str(self.database)):
            backup = helper.clone_database(str(self.database), self.root, "tx")
        with contextlib.closing(sqlite3.connect(backup)) as connection:
            self.assertEqual(connection.execute("SELECT value FROM entries ORDER BY rowid").fetchall(), self.expected)
        self.assertGreater(backup.stat().st_size, 0)
        self.assertEqual(set(self.parent.iterdir()), before)
        self.assertEqual(set(self.root.iterdir()), {self.parent, backup})

    def test_writer_guard_fences_real_special_character_database(self):
        before = set(self.parent.iterdir())
        with helper.sqlite_writer_guard(str(self.database), timeout=0.1):
            with contextlib.closing(sqlite3.connect(self.database, timeout=0.05)) as competitor:
                with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                    competitor.execute("BEGIN IMMEDIATE")
        with contextlib.closing(sqlite3.connect(self.database, timeout=0.05)) as competitor:
            competitor.execute("BEGIN IMMEDIATE")
            competitor.rollback()
        self.assertEqual(set(self.parent.iterdir()), before)

    def test_missing_special_character_source_is_never_created(self):
        missing = self.parent / "absent # ? % \x03.sqlite"
        before = set(self.parent.iterdir())
        with self.assertRaises(helper.ActivationError):
            helper._database_size_bytes(str(missing))
        with self.assertRaises(sqlite3.OperationalError):
            with helper.sqlite_writer_guard(str(missing), timeout=0.05):
                self.fail("missing source acquired a writer slot")
        with self.assertRaises(helper.ActivationError):
            helper.clone_database(str(missing), self.root, "tx")
        self.assertEqual(set(self.parent.iterdir()), before)
        self.assertEqual(set(self.root.iterdir()), {self.parent})


class SimpleLaunchdHelperTests(unittest.TestCase):
    def setUp(self):
        use_portable_clone(self)
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name).resolve()
        binary = self.root / "candidate"
        binary.write_text(f'''#!{sys.executable}
import contextlib, hashlib, json, os, sqlite3, sys
from pathlib import Path
if sys.argv[1:] == ["--build-identity"]:
    print(json.dumps({{"version": "1.0", "git_sha": "{'a' * 40}"}}))
    raise SystemExit(0)
assert sys.argv[1:] == ["--migrate-only"]
status = json.loads(Path(os.environ["TEST_STATUS_PATH"]).read_text())
assert status["state"] == "migration_started"
if os.environ.get("TEST_PROOF_PATH"):
    proof = json.loads(Path(os.environ["TEST_PROOF_PATH"]).read_text())
    with Path(os.environ["TEST_EVENTS"]).open("a") as stream:
        stream.write("proof-check:" + proof["phase"] + "\\n")
    assert proof["transaction_id"] == os.environ["TEST_TRANSACTION_ID"]
    assert proof["phase"] == "migration_started"
    assert proof["boundary"] == "attempted"
    assert proof["database_source"] == "existing"
    predecessor = proof["predecessor"]
    saved_binary = Path(predecessor["saved_binary_path"])
    assert saved_binary.parent == Path(os.environ["TEST_PROOF_PATH"]).parent
    assert hashlib.sha256(saved_binary.read_bytes()).hexdigest() == predecessor["binary_sha256"]
    assert predecessor["identity"] == {{"version": "0.9", "git_sha": "{'b' * 40}"}}
    backup = proof["backup"]
    backup_path = Path(backup["backup_path"])
    assert backup_path.is_file()
    assert backup_path.resolve().parent == Path(os.environ["TEST_PROOF_PATH"]).resolve().parent
    assert backup["backup_bytes"] == backup_path.stat().st_size > 0
    with contextlib.closing(sqlite3.connect(backup_path)) as backup_db:
        backup_contents = backup_db.execute("SELECT phase FROM changes ORDER BY rowid").fetchall()
    with contextlib.closing(sqlite3.connect(os.environ["PHOENIX_DB_PATH"])) as source_db:
        source_contents = source_db.execute("SELECT phase FROM changes ORDER BY rowid").fetchall()
    assert backup_contents == source_contents
    Path(os.environ["TEST_PROOF_OBSERVED"]).write_text(json.dumps({{
        "transaction_id": proof["transaction_id"], "phase": proof["phase"],
        "boundary": proof["boundary"], "database_source": proof["database_source"],
        "backup": backup, "predecessor": predecessor, "pre_migration_contents": backup_contents,
    }}))
with Path(os.environ["TEST_EVENTS"]).open("a") as stream:
    stream.write("migrate\\n")
with contextlib.closing(sqlite3.connect(os.environ["PHOENIX_DB_PATH"])) as db, db:
    db.execute("CREATE TABLE IF NOT EXISTS changes(phase TEXT)")
    db.execute("INSERT INTO changes VALUES (?)", (status["state"],))
if os.environ.get("FAIL_MIGRATION"):
    print("actual migration failure detail", file=sys.stderr, flush=True)
    raise SystemExit(7)
''')
        binary.chmod(0o755)
        self.database = self.root / "application.db"
        with contextlib.closing(sqlite3.connect(self.database)) as db, db:
            db.execute("CREATE TABLE changes(phase TEXT)")
        candidate_plist = self.root / "candidate.plist"
        self.environment = {
            "PHOENIX_DB_PATH": str(self.database),
            "TEST_STATUS_PATH": str(self.root / "status.json"),
            "TEST_EVENTS": str(self.root / "events"),
        }
        self.write_plist(candidate_plist)
        self.manifest = helper.Manifest(
            manifest_version=helper.HANDOFF_PROTOCOL_VERSION, transaction_id="unit-test", source_kind="local_head",
            source_commit="a" * 40, expected=helper.Identity("1.0", "a" * 40),
            candidate_binary=str(binary), candidate_binary_sha256=helper.sha256(binary),
            candidate_plist=str(candidate_plist), candidate_plist_sha256=helper.sha256(candidate_plist),
            target_binary=str(self.root / "installed"), target_plist=str(self.root / "installed.plist"),
            label="test.phoenix", helper_label="com.phoenix-ide.deploy.unit-test", uid=os.getuid(),
            health_url="http://127.0.0.1:18111/api/version", health_insecure_tls=False,
            additional_reserve_bytes=0, active_path=str(self.root / "active"), status_path=str(self.root / "status.json"),
            deployed_sha_path=str(self.root / "deployed.sha"), lock_path=str(self.root / "activate.lock"),
            claim_lock_path=str(self.root / "claim.lock"), created_at=helper.utc_now(),
        )
        self.previous_binary = f'''#!{sys.executable}
import json, sys
if sys.argv[1:] == ["--build-identity"]:
    print(json.dumps({{"version": "0.9", "git_sha": "{'b' * 40}"}}))
'''.encode()
        Path(self.manifest.target_binary).write_bytes(self.previous_binary)
        Path(self.manifest.target_binary).chmod(0o755)
        self.saved_previous = self.root / "previous-phoenix-ide"
        self.saved_previous.write_bytes(self.previous_binary)
        self.saved_previous.chmod(0o755)
        Path(self.manifest.target_plist).write_bytes(Path(self.manifest.candidate_plist).read_bytes())
        Path(self.manifest.active_path).write_text(self.manifest.transaction_id)
        helper.write_status(self.manifest, "prepared")
        self.launch = FakeLaunchctl(self.manifest)

    def write_plist(self, path):
        path.write_bytes(plistlib.dumps({
            "Label": "test.phoenix", "ProgramArguments": [str(self.root / "installed")],
            "EnvironmentVariables": self.environment,
        }))

    def refresh_plist(self):
        path = Path(self.manifest.candidate_plist)
        self.write_plist(path)
        self.manifest = dataclasses.replace(self.manifest, candidate_plist_sha256=helper.sha256(path))

    def activate(self, health_error=None):
        with mock.patch.object(helper, "Launchctl", return_value=self.launch), mock.patch.object(
            helper, "wait_for_identity", side_effect=health_error,
        ), mock.patch.object(
            helper, "fetch_identity", return_value=helper.Identity("0.9", "b" * 40),
        ), mock.patch.object(helper, "_confirm_pid_gone", return_value=True):
            return helper.activate(self.manifest)

    def status(self):
        return json.loads(Path(self.manifest.status_path).read_text())

    def changes(self):
        with contextlib.closing(sqlite3.connect(self.database)) as db:
            return db.execute("SELECT phase FROM changes").fetchall()

    def test_success_invokes_migration_once_after_durable_checkpoint_and_stop(self):
        self.assertEqual(self.activate(), "committed")
        backups = list(self.root.glob("database-backup-*.sqlite"))
        self.assertEqual(len(backups), 1)
        self.assertEqual(backups[0].stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backups[0])) as backup:
            self.assertEqual(backup.execute("PRAGMA integrity_check").fetchone(), ("ok",))
        self.assertEqual(self.changes(), [("migration_started",)])
        self.assertEqual((self.root / "events").read_text().splitlines(), ["stop", "migrate", "start"])
        self.assertEqual(self.launch.starts, [self.manifest.candidate_plist])
        self.assertEqual((self.root / "previous.plist").read_bytes(), Path(self.manifest.candidate_plist).read_bytes())
        self.assertEqual(Path(self.manifest.target_plist).read_bytes(), Path(self.manifest.candidate_plist).read_bytes())
        self.assertTrue(Path(self.manifest.target_plist).samefile(self.manifest.candidate_plist))
        self.assertEqual(Path(self.manifest.target_plist).stat().st_mode & 0o777, 0o600)
        self.assertEqual(Path(self.manifest.deployed_sha_path).read_text(), "a" * 40 + "\n")
        self.assertFalse(Path(self.manifest.active_path).exists())
        self.assertFalse(Path(self.manifest.candidate_binary).exists())
        self.assertEqual(self.saved_previous.read_bytes(), self.previous_binary)
        self.assertEqual(self.status()["state"], "committed")

    def first_install(self):
        self.database.unlink()
        Path(self.manifest.target_binary).unlink()
        Path(self.manifest.target_plist).unlink()
        self.launch.pid = None
        self.saved_previous.unlink()

    def test_boundary_capacity_accepts_exact_threshold_and_records_observation(self):
        required = 16 * 1024 * 1024 + min(helper._database_size_bytes(str(self.database)), 64 * 1024 * 1024) + 123
        with mock.patch.object(helper.shutil, "disk_usage", return_value=mock.Mock(free=required)):
            admission = helper._reserve_before_boundary(str(self.database), self.root, 123)
        self.assertEqual(required, admission["required_bytes"])
        self.assertEqual(required, admission["available_bytes"])
        self.assertEqual(123, admission["additional_reserve_bytes"])

    def test_boundary_capacity_checks_both_database_and_backup_filesystems(self):
        backup_directory = self.root / "separate-backup-volume"
        required = 16 * 1024 * 1024 + min(helper._database_size_bytes(str(self.database)), 64 * 1024 * 1024) + 123
        for scarce_path in (self.database.parent, backup_directory):
            with self.subTest(scarce_path=scarce_path):
                def capacity(path):
                    return mock.Mock(free=required - 1 if Path(path) == scarce_path else required)
                with mock.patch.object(helper.shutil, "disk_usage", side_effect=capacity) as usage:
                    with self.assertRaisesRegex(helper.ActivationError, "insufficient residual deploy space"):
                        helper._reserve_before_boundary(str(self.database), backup_directory, 123)
                self.assertEqual({Path(call.args[0]) for call in usage.call_args_list},
                                 {backup_directory, self.database.parent})

    def test_boundary_capacity_rejects_shortfall(self):
        required = 16 * 1024 * 1024 + min(helper._database_size_bytes(str(self.database)), 64 * 1024 * 1024) + 123
        with mock.patch.object(helper.shutil, "disk_usage", return_value=mock.Mock(free=required - 1)):
            with self.assertRaisesRegex(helper.ActivationError, f"need {required} bytes, have {required - 1}"):
                helper._reserve_before_boundary(str(self.database), self.root, 123)

    def test_shrink_after_preflight_fails_before_migration_or_database_mutation(self):
        initial = self.database.read_bytes()
        required = self.database.stat().st_size + 16 * 1024 * 1024 + self.manifest.additional_reserve_bytes
        with mock.patch.object(helper.shutil, "disk_usage", side_effect=[
            mock.Mock(free=required), mock.Mock(free=required), mock.Mock(free=0), mock.Mock(free=0),
        ]):
            result = self.activate()
        self.assertEqual("failed", result)
        self.assertNotIn(b"migration_started", self.database.read_bytes())
        self.assertEqual(initial, self.database.read_bytes())
        self.assertNotIn("migrate\\n", Path(self.root / "events").read_text() if (self.root / "events").exists() else "")
        self.assertEqual("not_crossed", json.loads(Path(self.manifest.status_path).with_suffix(".proof.json").read_text())["boundary"])

    def test_first_install_missing_database_runs_candidate_without_backup(self):
        self.first_install()
        self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.changes(), [("migration_started",)])
        self.assertEqual((self.root / "events").read_text().splitlines(), ["migrate", "start"])
        self.assertEqual(list(self.root.glob("database-backup-*.sqlite")), [])
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertEqual(proof["database_source"], "absent")
        self.assertIsNone(proof["backup"])
        self.assertEqual(proof["boundary"], "crossed")
        self.assertFalse(proof["recovery_eligible"])
        self.assertIsNone(proof["predecessor"])
        self.assertFalse(self.saved_previous.exists())

    def test_missing_database_with_predecessor_rejects_before_disruption(self):
        self.database.unlink()
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertIn("existing predecessor", self.status()["failure"])
        self.assertEqual(self.launch.stops, 0)
        self.assertEqual(self.launch.starts, [])
        self.assertFalse((self.root / "events").exists())
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), self.previous_binary)

    def test_missing_database_with_installed_artifacts_rejects_even_if_unloaded(self):
        self.database.unlink()
        self.launch.pid = None
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertIn("existing predecessor or installation", self.status()["failure"])
        self.assertFalse((self.root / "events").exists())

    def test_symlink_database_cannot_be_treated_as_first_install(self):
        self.first_install()
        self.database.symlink_to(self.root / "missing-target.db")
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertIn("existing regular file", self.status()["failure"])
        self.assertFalse((self.root / "events").exists())
        self.assertTrue(self.database.is_symlink())

    def test_first_install_database_appearing_before_boundary_fails_without_candidate(self):
        self.first_install()
        check = helper._first_install_admission
        calls = 0

        def appear_before_boundary(database_path, additional_reserve_bytes=0):
            nonlocal calls
            calls += 1
            if calls == 3:
                self.database.write_bytes(b"unexpected database")
            return check(database_path, additional_reserve_bytes)

        with mock.patch.object(helper, "_first_install_admission", side_effect=appear_before_boundary):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(calls, 3)
        self.assertIn("must still be absent", self.status()["failure"])
        self.assertEqual(list(self.root.glob("database-backup-*.sqlite")), [])
        self.assertFalse((self.root / "events").exists())
        self.assertFalse(Path(self.manifest.target_binary).exists())
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertEqual(proof["database_source"], "absent")
        self.assertIsNone(proof["backup"])
        self.assertEqual(proof["boundary"], "not_crossed")

    def test_first_install_space_reserve_uses_database_parent(self):
        self.first_install()
        usage = type("Usage", (), {"free": 16 * 1024 * 1024})()
        with mock.patch.object(helper.shutil, "disk_usage", return_value=usage) as disk_usage:
            self.assertEqual(helper._first_install_capacity(str(self.database)), 16 * 1024 * 1024)
        disk_usage.assert_called_once_with(self.database.parent)

    def test_first_install_additional_reserve_boundary_accepts_exact_and_rejects_shortfall(self):
        self.first_install()
        additional = 123
        required = 16 * 1024 * 1024 + additional
        for available in (required, required - 1):
            with self.subTest(available=available), mock.patch.object(
                helper.shutil, "disk_usage", return_value=mock.Mock(free=available)
            ) as disk_usage:
                if available == required:
                    self.assertEqual(
                        helper._first_install_admission(str(self.database), additional),
                        {"required_bytes": required, "available_bytes": required},
                    )
                else:
                    with self.assertRaisesRegex(helper.ActivationError, f"need {required} bytes, have {available}"):
                        helper._first_install_admission(str(self.database), additional)
            disk_usage.assert_called_once_with(self.database.parent)
        self.assertFalse(self.database.exists())

    def test_first_install_space_shrink_at_boundary_prevents_candidate_migration(self):
        self.first_install()
        self.manifest = dataclasses.replace(self.manifest, additional_reserve_bytes=123)
        required = 16 * 1024 * 1024 + self.manifest.additional_reserve_bytes
        with mock.patch.object(helper.shutil, "disk_usage", side_effect=[
            mock.Mock(free=required), mock.Mock(free=required), mock.Mock(free=required - 1),
        ]):
            self.assertEqual(self.activate(), "failed")
        self.assertIn(f"need {required} bytes, have {required - 1}", self.status()["failure"])
        self.assertFalse(self.database.exists())
        self.assertFalse((self.root / "events").exists())
        self.assertFalse(Path(self.manifest.target_binary).exists())
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertEqual("not_crossed", proof["boundary"])
        self.assertIsNone(proof["backup"])

    def test_first_install_insufficient_space_refuses_before_disruption(self):
        self.first_install()
        usage = type("Usage", (), {"free": 16 * 1024 * 1024 - 1})()
        with mock.patch.object(helper.shutil, "disk_usage", return_value=usage):
            self.assertEqual(self.activate(), "precondition_failed")
        self.assertIn("insufficient space", self.status()["failure"])
        self.assertFalse((self.root / "events").exists())

    def test_first_install_requires_durable_boundary_before_candidate(self):
        self.first_install()
        actual = helper.write_status

        def fail_boundary(manifest, state, **kwargs):
            if state == "migration_started":
                raise OSError("boundary status not durable")
            return actual(manifest, state, **kwargs)

        with mock.patch.object(helper, "write_status", side_effect=fail_boundary):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual((self.root / "events").read_text().splitlines(), ["stop"])
        self.assertFalse(Path(self.manifest.target_binary).exists())
        self.assertTrue(Path(self.manifest.active_path).exists())
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertEqual(proof["database_source"], "absent")
        self.assertIsNone(proof["backup"])
        self.assertEqual(proof["boundary"], "attempted")

    def test_clone_includes_rows_committed_only_to_the_wal(self):
        writer = sqlite3.connect(self.database)
        self.addCleanup(writer.close)
        writer.execute("PRAGMA journal_mode=WAL")
        with writer:
            writer.execute("INSERT INTO changes VALUES ('committed-in-wal')")
        self.assertGreater(Path(f"{self.database}-wal").stat().st_size, 0)
        with helper.sqlite_writer_guard(str(self.database)):
            backup = helper.clone_database(str(self.database), self.root, "tx")
        self.assertEqual(backup.stat().st_mode & 0o777, 0o600)
        with contextlib.closing(sqlite3.connect(backup)) as database:
            self.assertEqual(database.execute("PRAGMA integrity_check").fetchone(), ("ok",))
            self.assertEqual(database.execute("SELECT phase FROM changes").fetchall(), [("committed-in-wal",)])

    def test_clone_is_unaffected_by_later_source_writes(self):
        with helper.sqlite_writer_guard(str(self.database)):
            backup = helper.clone_database(str(self.database), self.root, "tx")
        with contextlib.closing(sqlite3.connect(self.database)) as database, database:
            database.execute("INSERT INTO changes VALUES ('after clone')")
        with contextlib.closing(sqlite3.connect(backup)) as database:
            self.assertEqual(database.execute("SELECT phase FROM changes").fetchall(), [])

    def test_reader_pinning_the_wal_prevents_the_clone(self):
        writer = sqlite3.connect(self.database)
        self.addCleanup(writer.close)
        writer.execute("PRAGMA journal_mode=WAL")
        reader = sqlite3.connect(self.database)
        self.addCleanup(reader.close)
        with writer:
            writer.execute("INSERT INTO changes VALUES ('one')")
        reader.execute("BEGIN")
        reader.execute("SELECT * FROM changes").fetchall()
        with writer:
            writer.execute("INSERT INTO changes VALUES ('two')")
        with self.assertRaisesRegex(helper.ActivationError, "checkpoint is blocked"):
            with helper.sqlite_writer_guard(str(self.database), timeout=0.05):
                self.fail("guard admitted a database with rows only in the WAL")

    def test_clone_failure_recovers_predecessor_without_migrating(self):
        with mock.patch.object(helper, "_clonefile", side_effect=OSError("unsupported")):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.changes(), [])
        self.assertEqual(self.launch.starts, [self.manifest.target_plist])
        self.assertIn("unchanged predecessor restored", self.status()["failure"])
        self.assertFalse(list(self.root.glob("database-backup-*.sqlite")))

    def test_writer_slot_is_held_during_the_clone(self):
        original = helper._clonefile
        attempted = []

        def compete(source, target):
            with contextlib.closing(sqlite3.connect(self.database, timeout=0.05)) as writer:
                with self.assertRaisesRegex(sqlite3.OperationalError, "locked"):
                    writer.execute("INSERT INTO changes VALUES ('competing writer')")
            attempted.append(True)
            return original(source, target)

        with mock.patch.object(helper, "_clonefile", side_effect=compete):
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(attempted, [True])
        self.assertEqual(self.changes(), [("migration_started",)])

    def test_capacity_does_not_require_a_full_size_copy(self):
        with mock.patch.object(helper, "_database_size_bytes", return_value=15 << 30), \
             mock.patch.object(helper.shutil, "disk_usage", return_value=mock.Mock(free=1 << 30)):
            self.assertEqual(helper._preflight_backup_capacity(str(self.database), self.root), 80 * 1024 * 1024)

    def test_writer_guard_acquisition_is_bounded_before_boundary(self):
        blocker = sqlite3.connect(self.database, timeout=0.05)
        self.addCleanup(blocker.close)
        blocker.execute("BEGIN IMMEDIATE")
        started = helper.time.monotonic()
        try:
            with self.assertRaises(sqlite3.OperationalError):
                with helper.sqlite_writer_guard(str(self.database), timeout=0.05):
                    self.fail("writer guard acquired despite competing reservation")
        finally:
            blocker.rollback()
        self.assertLess(helper.time.monotonic() - started, 0.75)

    def test_writer_guard_released_before_predecessor_recovery(self):
        def failed_backup(*_args, **_kwargs):
            with contextlib.closing(sqlite3.connect(self.database, timeout=0.05)) as writer, writer:
                with self.assertRaises(sqlite3.OperationalError):
                    writer.execute("INSERT INTO changes VALUES ('blocked')")
            raise helper.ActivationError("backup failed")

        def recover(_manifest, _launchctl, _captured, _previous_plist):
            with contextlib.closing(sqlite3.connect(self.database, timeout=0.05)) as writer, writer:
                writer.execute("INSERT INTO changes VALUES ('after guard release')")
            return 99

        with mock.patch.object(helper, "clone_database", side_effect=failed_backup), \
             mock.patch.object(helper, "restore_predecessor", side_effect=recover):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.changes(), [("after guard release",)])

    def test_deploy_manifest_protocol_four_accepts_and_three_rejects(self):
        raw = dataclasses.asdict(self.manifest)
        raw["expected"] = dataclasses.asdict(self.manifest.expected)
        path = self.root / "manifest.json"
        raw["manifest_version"] = 4
        path.write_text(json.dumps(raw))
        self.assertEqual(helper.Manifest.load(path).manifest_version, 4)
        raw["manifest_version"] = 3
        path.write_text(json.dumps(raw))
        with self.assertRaisesRegex(helper.ActivationError, "unsupported deployment manifest"):
            helper.Manifest.load(path)

    def enable_candidate_proof_witness(self):
        self.environment["TEST_PROOF_PATH"] = str(helper.transaction_proof_path(self.manifest))
        self.environment["TEST_PROOF_OBSERVED"] = str(self.root / "candidate-proof-observed.json")
        self.environment["TEST_TRANSACTION_ID"] = self.manifest.transaction_id
        self.refresh_plist()

    def test_completed_transaction_proof_survives_later_precondition_failure(self):
        self.assertEqual(self.activate(), "committed")
        transaction_a_proof_path = helper.transaction_proof_path(self.manifest)
        proof_a = json.loads(transaction_a_proof_path.read_text())
        self.assertEqual(proof_a["outcome"], "candidate_verified")
        self.assertEqual(proof_a["predecessor"]["identity"], {"version": "0.9", "git_sha": "b" * 40})
        self.assertEqual(proof_a["predecessor"]["binary_sha256"], helper.sha256(self.saved_previous))
        backup_a = Path(proof_a["backup"]["backup_path"])
        self.assertTrue(backup_a.is_file())
        self.assertEqual(proof_a["predecessor"]["saved_binary_path"], str(self.saved_previous))

        transaction_b_dir = self.root / "transaction-b"
        transaction_b_dir.mkdir()
        candidate_b = transaction_b_dir / "candidate"
        candidate_b.write_bytes(Path(self.manifest.target_binary).read_bytes())
        candidate_b.chmod(0o700)
        plist_b = transaction_b_dir / "candidate.plist"
        plist_b.write_bytes(Path(self.manifest.candidate_plist).read_bytes())
        manifest_b = dataclasses.replace(
            self.manifest,
            transaction_id="transaction-b",
            helper_label=f"{helper.DEPLOY_HELPER_LABEL_PREFIX}.transaction-b",
            candidate_binary=str(candidate_b),
            candidate_binary_sha256=helper.sha256(candidate_b),
            candidate_plist=str(plist_b),
            candidate_plist_sha256=helper.sha256(plist_b),
        )
        helper.write_status(manifest_b, "prepared")
        Path(manifest_b.active_path).write_text(manifest_b.transaction_id)
        stops_before = self.launch.stops
        with mock.patch.object(helper, "validate_pre_disruption_handoff",
                               side_effect=helper.ActivationError("second transaction precondition rejected")):
            with mock.patch.object(helper, "Launchctl", return_value=self.launch):
                self.assertEqual(helper.activate(manifest_b), "precondition_failed")

        proof_a_after = json.loads(transaction_a_proof_path.read_text())
        self.assertEqual(proof_a_after["transaction_id"], self.manifest.transaction_id)
        self.assertEqual(proof_a_after["predecessor"], proof_a["predecessor"])
        self.assertEqual(proof_a_after["backup"], proof_a["backup"])
        self.assertEqual(self.saved_previous.read_bytes(), self.previous_binary)
        self.assertEqual(helper.sha256(self.saved_previous), proof_a_after["predecessor"]["binary_sha256"])

        current = json.loads(Path(manifest_b.status_path).with_suffix(".proof.json").read_text())
        self.assertEqual(current["transaction_id"], manifest_b.transaction_id)
        self.assertEqual(current["outcome"], "failed")
        self.assertEqual(self.launch.stops, stops_before)

    def test_transaction_proof_fsync_failures_abort_before_stopping_predecessor(self):
        actual_atomic_write = helper.atomic_write
        transaction_path = helper.transaction_proof_path(self.manifest)

        def fail_transaction_file_fsync(path, data, mode=0o600):
            if Path(path) == transaction_path:
                raise OSError("proof file fsync failed")
            return actual_atomic_write(path, data, mode)

        with mock.patch.object(helper, "atomic_write", side_effect=fail_transaction_file_fsync):
            self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)
        self.assertIn("failure proof persistence failed", self.status()["failure"])


    def test_transaction_proof_directory_fsync_failure_aborts_before_stopping(self):
        transaction_path = helper.transaction_proof_path(self.manifest)
        actual_fsync_dir = helper.fsync_dir

        def fail_transaction_directory_fsync(path):
            if Path(path) == transaction_path.parent:
                raise OSError("proof directory fsync failed")
            return actual_fsync_dir(path)

        with mock.patch.object(helper, "fsync_dir", side_effect=fail_transaction_directory_fsync):
            self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)
        self.assertIn("failure proof persistence failed", self.status()["failure"])

    def test_candidate_reopens_durable_migration_proof_before_migrating_existing_source(self):
        self.enable_candidate_proof_witness()
        with contextlib.closing(sqlite3.connect(self.database)) as database, database:
            database.execute("INSERT INTO changes VALUES ('pre-migration')")

        self.assertEqual(self.activate(), "committed")

        observed = json.loads((self.root / "candidate-proof-observed.json").read_text())
        final = json.loads(Path(self.manifest.status_path).with_suffix(".proof.json").read_text())
        self.assertEqual(observed["transaction_id"], self.manifest.transaction_id)
        self.assertEqual(observed["phase"], "migration_started")
        self.assertEqual(observed["boundary"], "attempted")
        self.assertEqual(observed["database_source"], "existing")
        self.assertEqual(final["transaction_id"], observed["transaction_id"])
        self.assertEqual(final["phase"], "candidate_verified")
        self.assertEqual(final["boundary"], "crossed")
        self.assertEqual(final["database_source"], "existing")
        backup = observed["backup"]
        final_backup = final["backup"]
        self.assertEqual(final_backup, backup)
        self.assertEqual(final["predecessor"], observed["predecessor"])
        self.assertEqual(final["predecessor"]["saved_binary_path"], str(self.saved_previous))
        self.assertEqual(helper.sha256(self.saved_previous), final["predecessor"]["binary_sha256"])
        backup_path = Path(backup["backup_path"])
        self.assertTrue(backup_path.is_file())
        self.assertEqual(backup["backup_bytes"], backup_path.stat().st_size)
        with contextlib.closing(sqlite3.connect(backup_path)) as database:
            self.assertEqual(database.execute("SELECT phase FROM changes ORDER BY rowid").fetchall(),
                             [("pre-migration",)])
        self.assertEqual(observed["pre_migration_contents"], [["pre-migration"]])
        self.assertEqual(self.changes(), [("pre-migration",), ("migration_started",)])

    def test_candidate_proof_witness_rejects_missing_pre_migration_publication(self):
        self.enable_candidate_proof_witness()
        write_proof = helper.write_proof

        def omit_migration_publication(manifest, **fields):
            if fields.get("phase") != "migration_started" or fields.get("outcome") == "failed":
                write_proof(manifest, **fields)

        with mock.patch.object(helper, "write_proof", side_effect=omit_migration_publication):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.changes(), [])
        self.assertFalse(Path(self.environment["TEST_PROOF_OBSERVED"]).exists())
        proof = json.loads(Path(self.environment["TEST_PROOF_PATH"]).read_text())
        self.assertIn("proof-check:backup_retained", (self.root / "events").read_text().splitlines())
        self.assertIn("candidate migration exited 1", self.status()["failure"])
        self.assertEqual(proof["phase"], "migration_started")
        self.assertEqual(proof["outcome"], "failed")
        self.assertEqual(proof["boundary"], "attempted")
        self.assertTrue(Path(proof["backup"]["backup_path"]).is_file())

    def test_success_records_durable_backup_proof(self):
        self.assertEqual(self.activate(), "committed")
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertEqual(proof["outcome"], "candidate_verified")
        self.assertTrue(proof["recovery_eligible"])
        self.assertEqual(proof["transaction_id"], self.manifest.transaction_id)
        self.assertEqual(proof["predecessor"]["identity"], {"version": "0.9", "git_sha": "b" * 40})
        self.assertEqual(proof["predecessor"]["saved_binary_path"], str(self.saved_previous))
        self.assertEqual(proof["predecessor"]["binary_sha256"], helper.sha256(self.saved_previous))
        self.assertEqual(self.saved_previous.read_bytes(), self.previous_binary)
        self.assertEqual(Path(proof["backup"]["backup_path"]).parent, self.saved_previous.parent)
        self.assertEqual(proof["boundary"], "crossed")

    def test_unhealthy_predecessor_without_captured_identity_does_not_block_forward_repair(self):
        with mock.patch.object(helper, "capture_predecessor", return_value=None):
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.pid, 99)
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertFalse(proof["recovery_eligible"])
        self.assertIsNone(proof["predecessor"])
        self.assertEqual(self.saved_previous.read_bytes(), self.previous_binary)

    def test_missing_saved_predecessor_refuses_before_disruption(self):
        self.saved_previous.unlink()
        self.assert_saved_predecessor_refused()

    def test_tampered_saved_predecessor_refuses_before_disruption(self):
        self.saved_previous.write_bytes(b"not the authenticated predecessor")
        self.assert_saved_predecessor_refused()

    def test_saved_predecessor_must_match_freshly_captured_installed_bytes(self):
        Path(self.manifest.target_binary).write_bytes(self.previous_binary + b"\n# changed since preparation\n")
        self.assert_saved_predecessor_refused()

    def test_symlink_saved_predecessor_refuses_before_disruption(self):
        self.saved_previous.unlink()
        self.saved_previous.symlink_to(self.manifest.target_binary)
        self.assert_saved_predecessor_refused()

    def assert_saved_predecessor_refused(self):
        target = Path(self.manifest.target_binary).read_bytes()
        canonical = Path(self.manifest.target_plist).read_bytes()
        database = self.database.read_bytes()
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertIn("saved predecessor binary", self.status()["failure"])
        self.assertEqual(self.launch.stops, 0)
        self.assertEqual(self.launch.starts, [])
        self.assertEqual(self.launch.pid, 41)
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), target)
        self.assertEqual(Path(self.manifest.target_plist).read_bytes(), canonical)
        self.assertEqual(self.database.read_bytes(), database)
        self.assertFalse((self.root / "previous.plist").exists())
        self.assertFalse((self.root / "events").exists())
        self.assertFalse(list(self.root.glob("database-backup-*.sqlite")))
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertEqual(proof["boundary"], "not_crossed")
        self.assertFalse(proof.get("recovery_eligible", False))
        self.assertNotIn("saved_binary_path", proof.get("predecessor") or {})

    def test_pre_stop_capacity_failure_preserves_predecessor_without_quarantine(self):
        with mock.patch.object(helper, "_preflight_backup_capacity", side_effect=helper.ActivationError("no capacity")):
            self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)
        self.assertEqual(self.launch.starts, [])
        self.assertEqual(self.launch.pid, 41)
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), self.previous_binary)
        self.assertEqual(Path(self.manifest.target_plist).read_bytes(), Path(self.manifest.candidate_plist).read_bytes())

    def test_post_stop_capacity_failure_restores_only_verified_absent_predecessor(self):
        capacity = helper._preflight_backup_capacity
        calls = 0
        def fail_after_stop(database_path, directory, additional_reserve_bytes=0):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise helper.ActivationError("capacity changed after stop")
            return capacity(database_path, directory, additional_reserve_bytes)
        with mock.patch.object(helper, "_preflight_backup_capacity", side_effect=fail_after_stop):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [self.manifest.target_plist])
        self.assertEqual(self.launch.pid, 99)
        self.assertTrue(Path(self.manifest.target_plist).exists())
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), self.previous_binary)
        self.assertFalse(Path(self.manifest.active_path).exists())
        self.assertIn("unchanged predecessor restored and exact identity verified", self.status()["failure"])

    def test_recovered_canonical_plist_passes_actual_dev_restart_preflight(self):
        dev_spec = importlib.util.spec_from_file_location("devpy_recovery_preflight_test", ROOT / "dev.py")
        dev = importlib.util.module_from_spec(dev_spec)
        sys.modules[dev_spec.name] = dev
        dev_spec.loader.exec_module(dev)
        plist = Path(self.manifest.candidate_plist)
        data = plistlib.loads(plist.read_bytes())
        installed_binary = self.root / "phoenix-ide"
        Path(self.manifest.target_binary).rename(installed_binary)
        self.manifest = dataclasses.replace(self.manifest, target_binary=str(installed_binary))
        data["ProgramArguments"] = [str(installed_binary)]
        data.update({"KeepAlive": True, "Sockets": {"Listeners": {"SockServiceName": "18111", "SockType": "stream"}}})
        plist.write_bytes(plistlib.dumps(data))
        Path(self.manifest.target_plist).write_bytes(plist.read_bytes())
        self.manifest = dataclasses.replace(self.manifest, candidate_plist_sha256=helper.sha256(plist))
        Path(self.manifest.deployed_sha_path).write_text("b" * 40 + "\n")
        self.launch.manifest = self.manifest
        capacity = helper._preflight_backup_capacity
        calls = 0
        def fail_after_stop(database_path, directory, additional_reserve_bytes=0):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise helper.ActivationError("capacity changed after stop")
            return capacity(database_path, directory, additional_reserve_bytes)
        def start(old_pid, *, plist_path=None):
            self.assertEqual(plist_path, self.manifest.target_plist)
            self.assertTrue(Path(plist_path).is_file())
            return FakeLaunchctl.start(self.launch, old_pid, plist_path=plist_path)
        with mock.patch.object(helper, "_preflight_backup_capacity", side_effect=fail_after_stop), \
             mock.patch.object(self.launch, "start", side_effect=start):
            self.assertEqual(self.activate(), "failed")
        loaded_path = self.launch.starts[-1]
        inspection = dev.LoadedLaunchdJob("running", self.launch.pid, True, loaded_path,
                                          self.manifest.target_binary, ("18111",))
        identity = dev.RuntimeIdentity("0.9", "b" * 40)
        with mock.patch.object(dev, "LAUNCHD_INSTALL_DIR", self.root), \
             mock.patch.object(dev, "LAUNCHD_LABEL", self.manifest.label), \
             mock.patch.object(dev, "LAUNCHD_PLIST_PATH", Path(self.manifest.target_plist)), \
             mock.patch.object(dev, "PROD_SHA_PATH", Path(self.manifest.deployed_sha_path)), \
             mock.patch.object(dev, "_inspect_launchd_job", return_value=inspection), \
             mock.patch.object(dev, "_current_prod_identity", return_value=identity), \
             mock.patch.object(dev, "_binary_identity", return_value=identity):
            installed = dev._installed_launchd_runtime_for_restart()
        self.assertEqual(installed.pid, self.launch.pid)
        self.assertTrue(Path(loaded_path).samefile(self.manifest.target_plist))
        self.assertFalse((self.root / "previous.plist").exists())

    def test_recovery_start_failure_requarantines_published_canonical(self):
        def fail_start(_old_pid, *, plist_path=None):
            self.assertEqual(plist_path, self.manifest.target_plist)
            self.assertTrue(Path(plist_path).is_file())
            self.launch.starts.append(plist_path)
            self.launch.pid = 99
            raise helper.ActivationError("bootstrap failed after loading")
        with mock.patch.object(helper, "_reserve_before_boundary", side_effect=helper.ActivationError("no reserve")), \
             mock.patch.object(self.launch, "start", side_effect=fail_start):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [self.manifest.target_plist])
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.launch.stops, 1)
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue((self.root / "previous.plist").exists())
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertIn("teardown uncertain", self.status()["failure"])

    def test_recovery_changed_pid_is_not_stopped(self):
        def changed_pid(_manifest, _identity):
            self.launch.pid = 12345
            raise helper.ActivationError("another runtime appeared")
        with mock.patch.object(helper, "_reserve_before_boundary", side_effect=helper.ActivationError("no reserve")):
            self.assertEqual(self.activate(changed_pid), "failed")
        self.assertEqual(self.launch.pid, 12345)
        self.assertEqual(self.launch.stops, 1)
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue((self.root / "previous.plist").exists())
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertIn("teardown uncertain", self.status()["failure"])

    def test_real_launchctl_stop_rechecks_expected_recovery_pid(self):
        launch = helper.Launchctl(self.manifest)
        with mock.patch.object(launch, "inspect", return_value=("running", 12345)), \
             mock.patch.object(launch, "run") as run:
            with self.assertRaisesRegex(helper.ActivationError, "changed before bootout"):
                launch.stop(expected_pid=99)
        run.assert_not_called()

    def test_recovery_health_failure_requarantines_published_canonical(self):
        with mock.patch.object(helper, "_reserve_before_boundary", side_effect=helper.ActivationError("no reserve")):
            self.assertEqual(self.activate(helper.ActivationError("predecessor health failed")), "failed")
        self.assertEqual(self.launch.starts, [self.manifest.target_plist])
        self.assertIsNone(self.launch.pid)
        self.assertEqual(self.launch.stops, 2)
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue((self.root / "previous.plist").exists())
        self.assertTrue(Path(self.manifest.active_path).exists())

    def test_recovery_publication_ambiguous_failure_requarantines_canonical(self):
        original = helper.atomic_write
        def ambiguous(path, data, mode=0o600):
            result = original(path, data, mode)
            if path == Path(self.manifest.target_plist):
                raise OSError("publication fsync uncertain")
            return result
        with mock.patch.object(helper, "_reserve_before_boundary", side_effect=helper.ActivationError("no reserve")), \
             mock.patch.object(helper, "atomic_write", side_effect=ambiguous):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [])
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue((self.root / "previous.plist").exists())
        self.assertTrue(Path(self.manifest.active_path).exists())

    def test_recovery_publication_failure_never_starts_and_requarantines(self):
        capacity = helper._preflight_backup_capacity
        original_write = helper.atomic_write
        calls = 0

        def fail_after_stop(database_path, directory, additional_reserve_bytes=0):
            nonlocal calls
            calls += 1
            if calls == 2:
                raise helper.ActivationError("capacity changed after stop")
            return capacity(database_path, directory, additional_reserve_bytes)

        def fail_canonical(path, data, mode=0o600):
            if path == Path(self.manifest.target_plist):
                raise OSError("cannot publish predecessor")
            return original_write(path, data, mode)

        with mock.patch.object(helper, "_preflight_backup_capacity", side_effect=fail_after_stop), mock.patch.object(
            helper, "atomic_write", side_effect=fail_canonical,
        ):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [])
        self.assertIsNone(self.launch.pid)
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue((self.root / "previous.plist").exists())
        self.assertTrue(Path(self.manifest.active_path).exists())
        proof = json.loads((self.root / "status.proof.json").read_text())
        self.assertNotEqual(proof.get("recovery_outcome"), "predecessor_recovered_verified")
        self.assertIn("recovery uncertainty", self.status()["failure"])

    def test_untrusted_predecessor_does_not_block_forward_repair(self):
        Path(self.manifest.target_binary).write_bytes(b"untrusted artifact")
        self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.changes(), [("migration_started",)])
        self.assertIsNone(json.loads((self.root / "status.proof.json").read_text())["predecessor"])

    def test_boundary_write_ambiguity_never_starts_or_restores_predecessor(self):
        actual = helper.write_status
        def ambiguous(manifest, state, **kwargs):
            if state == "migration_started":
                actual(manifest, state, **kwargs)
                raise OSError("directory fsync result ambiguous")
            return actual(manifest, state, **kwargs)
        with mock.patch.object(helper, "write_status", side_effect=ambiguous):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [])
        self.assertIsNone(self.launch.pid)
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), self.previous_binary)
        self.assertTrue(Path(self.manifest.active_path).exists())

    def test_poststart_failure_proof_write_error_does_not_prevent_teardown(self):
        original = helper.write_proof

        def failed_proof(manifest, **fields):
            if fields.get("outcome") == "failed":
                raise OSError(28, "No space left on device")
            return original(manifest, **fields)

        with mock.patch.object(helper, "write_proof", side_effect=failed_proof):
            self.assertEqual(self.activate(helper.ActivationError("unhealthy candidate")), "failed")
        self.assertIsNone(self.launch.pid)
        self.assertEqual(self.launch.stops, 2)
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertIn("failure proof persistence failed", self.status()["failure"])

    def test_poststart_terminal_status_failure_keeps_claim_after_candidate_stop(self):
        actual = helper.write_status

        def failed_status(manifest, state, **kwargs):
            if state == "failed":
                raise OSError(28, "No space left on device")
            return actual(manifest, state, **kwargs)

        with mock.patch.object(helper, "write_status", side_effect=failed_status):
            self.assertEqual(self.activate(helper.ActivationError("unhealthy candidate")), "failed")
        self.assertIsNone(self.launch.pid)
        self.assertEqual(self.launch.stops, 2)
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertEqual(self.status()["state"], "verifying")

    def test_terminal_status_write_error_retains_claim_after_safe_recovery(self):
        actual = helper.write_status

        def failed_status(manifest, state, **kwargs):
            if state == "failed":
                raise OSError(28, "No space left on device")
            return actual(manifest, state, **kwargs)

        with mock.patch.object(helper, "_reserve_before_boundary", side_effect=helper.ActivationError("no reserve")), \
             mock.patch.object(helper, "write_status", side_effect=failed_status):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [self.manifest.target_plist])
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertEqual(self.status()["state"], "stopping")

    def test_ambiguous_boundary_and_failure_persistence_errors_still_stop_candidate(self):
        actual_status = helper.write_status
        actual_proof = helper.write_proof

        def ambiguous(manifest, state, **kwargs):
            if state == "migration_started":
                actual_status(manifest, state, **kwargs)
                raise OSError("directory fsync result ambiguous")
            if state == "failed":
                raise OSError(28, "No space left on device")
            return actual_status(manifest, state, **kwargs)

        def failed_proof(manifest, **fields):
            if fields.get("outcome") == "failed":
                raise OSError(28, "No space left on device")
            return actual_proof(manifest, **fields)

        with mock.patch.object(helper, "write_status", side_effect=ambiguous), \
             mock.patch.object(helper, "write_proof", side_effect=failed_proof):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.launch.starts, [])
        self.assertIsNone(self.launch.pid)
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertEqual(self.status()["state"], "migration_started")

    def test_staged_cleanup_failure_does_not_override_failure_or_claim(self):
        unlink = Path.unlink

        def fail_staged_cleanup(path, *args, **kwargs):
            if path.name.startswith(".installed.") and not path.name.startswith(".installed.plist."):
                raise OSError("staged binary busy")
            return unlink(path, *args, **kwargs)

        with mock.patch.object(Path, "unlink", autospec=True, side_effect=fail_staged_cleanup):
            self.assertEqual(self.activate(helper.ActivationError("unhealthy candidate")), "failed")
        self.assertIsNone(self.launch.pid)
        self.assertEqual(self.status()["state"], "failed")
        self.assertTrue(Path(self.manifest.active_path).exists())

    def test_success_cleanup_error_keeps_verified_runtime_running(self):
        candidate = Path(self.manifest.candidate_binary)
        unlink = Path.unlink

        def unlink_except_candidate(path, *args, **kwargs):
            if path == candidate:
                raise PermissionError("temporary binary is busy")
            return unlink(path, *args, **kwargs)

        with mock.patch.object(Path, "unlink", autospec=True, side_effect=unlink_except_candidate), \
             mock.patch("builtins.print") as output:
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.status()["state"], "committed")
        self.assertFalse(Path(self.manifest.active_path).exists())
        self.assertTrue(candidate.is_file())
        self.assertTrue(any("left temporary binary" in str(call) for call in output.call_args_list))

    def test_committed_report_failure_preserves_successful_runtime_and_status(self):
        def report(*args, **_kwargs):
            if args == (f"{self.manifest.transaction_id}: committed",):
                raise OSError("activation log is full")

        with mock.patch("builtins.print", side_effect=report):
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.status()["state"], "committed")
        self.assertFalse(Path(self.manifest.active_path).exists())
        self.assertTrue(Path(self.manifest.target_plist).samefile(self.manifest.candidate_plist))
        self.assertEqual(Path(self.manifest.deployed_sha_path).read_text(), "a" * 40 + "\n")

    def test_committed_cleanup_warning_failure_preserves_success(self):
        candidate = Path(self.manifest.candidate_binary)
        unlink = Path.unlink

        def unlink_except_candidate(path, *args, **kwargs):
            if path == candidate:
                raise PermissionError("temporary binary is busy")
            return unlink(path, *args, **kwargs)

        def report(*args, **_kwargs):
            if args and "left temporary binary" in args[0]:
                raise OSError("activation log is full")

        with mock.patch.object(Path, "unlink", autospec=True, side_effect=unlink_except_candidate), \
             mock.patch("builtins.print", side_effect=report):
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.status()["state"], "committed")
        self.assertFalse(Path(self.manifest.active_path).exists())
        self.assertTrue(candidate.is_file())
        self.assertTrue(Path(self.manifest.target_plist).samefile(self.manifest.candidate_plist))

    def test_committed_claim_release_failure_preserves_runtime_and_evidence(self):
        with mock.patch.object(helper, "release_claim", return_value=False), \
             mock.patch("builtins.print") as output:
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.status()["state"], "committed")
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertTrue(Path(self.manifest.candidate_binary).is_file())
        self.assertTrue(Path(self.manifest.target_plist).samefile(self.manifest.candidate_plist))
        self.assertTrue(any("claim no longer matches" in str(call) for call in output.call_args_list))

    def test_committed_claim_unlink_fsync_and_warning_failures_preserve_runtime(self):
        active = Path(self.manifest.active_path)
        fsync_dir = helper.fsync_dir

        def fail_after_claim_unlink(path):
            if path == active.parent and not active.exists():
                raise OSError("claim directory fsync failed")
            return fsync_dir(path)

        def report(*args, **_kwargs):
            if args and "could not release its claim" in args[0]:
                raise OSError("activation log is full")

        with mock.patch.object(helper, "fsync_dir", side_effect=fail_after_claim_unlink), \
             mock.patch("builtins.print", side_effect=report):
            self.assertEqual(self.activate(), "committed")
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.status()["state"], "committed")
        self.assertFalse(active.exists())
        self.assertTrue(Path(self.manifest.candidate_binary).is_file())
        self.assertTrue(Path(self.manifest.target_plist).samefile(self.manifest.candidate_plist))

    def test_partial_migration_failure_never_starts_a_runtime_or_restores_data(self):
        self.environment["FAIL_MIGRATION"] = "1"
        self.refresh_plist()
        self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.changes(), [("migration_started",)])
        self.assertEqual(self.launch.starts, [])
        self.assertIsNone(self.launch.pid)
        self.assertTrue(Path(self.manifest.active_path).exists())
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertTrue(self.status()["failure"].startswith("migration_started:"))
        self.assertIn("exited 7", self.status()["failure"])
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), Path(self.manifest.candidate_binary).read_bytes())
        proof_path = self.root / "status.proof.json"
        proof = json.loads(proof_path.read_text())
        self.assertEqual(proof["predecessor"]["saved_binary_path"], str(self.saved_previous))
        self.assertEqual(proof["predecessor"]["binary_sha256"], helper.sha256(self.saved_previous))
        self.assertEqual(self.saved_previous.read_bytes(), self.previous_binary)
        backup = Path(proof["backup"]["backup_path"])
        with contextlib.closing(sqlite3.connect(backup)) as database:
            self.assertEqual(database.execute("SELECT phase FROM changes").fetchall(), [])
        paths = [self.saved_previous, backup, proof_path, self.root / "previous.plist",
                 Path(self.manifest.candidate_binary), Path(self.manifest.status_path), self.root / "events"]
        before = {path: path.read_bytes() for path in paths}
        with self.assertRaisesRegex(helper.ActivationError, "fresh prepared"):
            self.activate()
        self.assertEqual({path: path.read_bytes() for path in paths}, before)
        self.assertEqual(self.launch.stops, 2)

    def test_migration_stderr_is_preserved_in_helper_output(self):
        self.environment["FAIL_MIGRATION"] = "1"
        self.refresh_plist()
        manifest_path = self.root / "manifest.json"
        manifest_path.write_text(json.dumps(dataclasses.asdict(self.manifest)))
        runner = '''import importlib.util, sys
from pathlib import Path
spec = importlib.util.spec_from_file_location("runner_helper", sys.argv[1])
h = importlib.util.module_from_spec(spec); sys.modules[spec.name] = h; spec.loader.exec_module(h)
class Launch:
    def __init__(self, manifest):
        self.manifest = manifest; self.pid = 41
        self.target = f"gui/{manifest.uid}/{manifest.label}"
        self.domain = f"gui/{manifest.uid}"
    def inspect(self):
        return ("running", self.pid) if self.pid is not None else ("not_loaded", None)
    def wait(self, predicate, _deadline, _description):
        state = self.inspect()
        if not predicate(*state): raise RuntimeError(f"unexpected fake state: {state}")
        return state
    def run(self, command, **kwargs):
        if command[:2] == ["launchctl", "bootout"]: self.pid = None
        return h.subprocess.CompletedProcess(command, 0, "", "")
    def stop(self):
        old, self.pid = self.pid, None
        return old
h.Launchctl = Launch
if sys.platform != "darwin": h._clonefile = h.shutil.copyfile
h.fetch_identity = lambda *args, **kwargs: h.Identity("0.9", "b" * 40)
result = h.activate(h.Manifest.load(Path(sys.argv[2])))
raise SystemExit(0 if result == "committed" else 1)
'''
        result = subprocess.run([sys.executable, "-c", runner, str(Path(helper.__file__)),
                                 str(manifest_path)], capture_output=True, text=True)
        self.assertEqual(result.returncode, 1)
        self.assertIn("actual migration failure detail", result.stderr)
        self.assertIn("requires manual recovery", result.stderr)
        self.assertIn("running candidate migrations", result.stdout)

    def test_failed_health_stops_candidate_without_starting_predecessor(self):
        self.assertEqual(self.activate(helper.ActivationError("wrong candidate identity")), "failed")
        self.assertEqual(self.changes(), [("migration_started",)])
        self.assertEqual(self.launch.starts, [self.manifest.candidate_plist])
        self.assertEqual(self.launch.stops, 2)
        self.assertIsNone(self.launch.pid)
        self.assertTrue(self.status()["failure"].startswith("verifying:"))
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertFalse(Path(self.manifest.deployed_sha_path).exists())

    def test_teardown_error_is_reported_without_claiming_service_stopped(self):
        original_stop = self.launch.stop
        def stop():
            if self.launch.stops:
                raise helper.ActivationError("launchctl stop denied")
            return original_stop()
        self.launch.stop = stop
        self.assertEqual(self.activate(helper.ActivationError("unhealthy candidate")), "failed")
        self.assertIn("stopping failed: launchctl stop denied", self.status()["failure"])
        self.assertEqual(self.launch.pid, 99)
        self.assertTrue(Path(self.manifest.active_path).exists())

    def test_checksum_failure_leaves_current_runtime_artifacts_unchanged(self):
        Path(self.manifest.candidate_binary).write_bytes(b"damaged candidate")
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)
        self.assertEqual(self.launch.pid, 41)
        self.assertEqual(Path(self.manifest.target_binary).read_bytes(), self.previous_binary)
        self.assertEqual(Path(self.manifest.target_plist).read_bytes(), Path(self.manifest.candidate_plist).read_bytes())
        self.assertFalse(Path(self.manifest.active_path).exists())
        self.assertEqual(self.changes(), [])

    def test_installer_staging_failure_happens_before_stop(self):
        with mock.patch.object(helper, "prepare_atomic_install", side_effect=OSError("no space")):
            self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)
        self.assertEqual(Path(self.manifest.target_plist).read_bytes(), Path(self.manifest.candidate_plist).read_bytes())

    def test_wrong_embedded_identity_is_refused_before_stop(self):
        expected = helper.Identity("different-version", "a" * 40)
        self.manifest = dataclasses.replace(self.manifest, expected=expected)
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)

    def test_failed_migration_checkpoint_prevents_candidate_database_write(self):
        actual_write = helper.write_status
        def write(manifest, state, **kwargs):
            if state == "migration_started":
                raise OSError("cannot persist migration checkpoint")
            return actual_write(manifest, state, **kwargs)
        with mock.patch.object(helper, "write_status", side_effect=write):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.changes(), [])
        self.assertEqual(self.launch.starts, [])
        self.assertTrue(self.status()["failure"].startswith("migration_started:"))

    def test_failed_publication_stops_candidate_and_removes_autoload_plist(self):
        actual_write = helper.atomic_write
        def write(path, data, mode=0o600):
            if path == Path(self.manifest.deployed_sha_path):
                raise OSError("identity persistence failed")
            return actual_write(path, data, mode)
        with mock.patch.object(helper, "atomic_write", side_effect=write):
            self.assertEqual(self.activate(), "failed")
        self.assertFalse(Path(self.manifest.target_plist).exists())
        self.assertIsNone(self.launch.pid)
        self.assertTrue(self.status()["failure"].startswith("publishing:"))

    def test_pid_change_after_health_is_refused_and_candidate_is_stopped(self):
        def health(_manifest):
            self.launch.pid = 100
        with mock.patch.object(helper, "Launchctl", return_value=self.launch), \
             mock.patch.object(helper, "wait_for_identity", side_effect=health), \
             mock.patch.object(helper, "fetch_identity", return_value=helper.Identity("0.9", "b" * 40)):
            self.assertEqual(helper.activate(self.manifest), "failed")
        self.assertIsNone(self.launch.pid)
        self.assertIn("PID changed", self.status()["failure"])
        self.assertFalse(Path(self.manifest.target_plist).exists())

    def test_migration_timeout_stops_without_starting_any_runtime(self):
        run = helper.subprocess.run
        def execute(command, **kwargs):
            if command[-1] == "--migrate-only":
                self.assertEqual(kwargs["timeout"], 600)
                raise subprocess.TimeoutExpired(command, helper.MIGRATION_TIMEOUT_SECS)
            return run(command, **kwargs)
        with mock.patch.object(helper.subprocess, "run", side_effect=execute):
            self.assertEqual(self.activate(), "failed")
        self.assertEqual(self.changes(), [])
        self.assertEqual(self.launch.starts, [])
        self.assertIsNone(self.launch.pid)
        self.assertIn("migration_started:", self.status()["failure"])

    def test_concurrent_main_invocation_does_not_bootout_running_owner_helper(self):
        manifest_path = self.root / "manifest.json"
        manifest_path.write_text(json.dumps(dataclasses.asdict(self.manifest)))
        argv = ["helper", "--manifest", str(manifest_path), "--helper-label",
                self.manifest.helper_label, "--uid", str(os.getuid())]
        with mock.patch.object(sys, "argv", argv), \
             mock.patch.object(helper, "activate", side_effect=helper.ConcurrentDeploy("busy")), \
             mock.patch.object(helper, "request_helper_bootout") as bootout:
            self.assertEqual(helper.main(), 1)
        bootout.assert_not_called()

    def test_owned_claim_and_shared_operation_lock_are_required(self):
        Path(self.manifest.active_path).write_text("someone-else")
        with self.assertRaises(helper.ConcurrentDeploy):
            self.activate()
        self.assertEqual(Path(self.manifest.active_path).read_text(), "someone-else")
        Path(self.manifest.active_path).write_text(self.manifest.transaction_id)
        with Path(self.manifest.lock_path).open("a+") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with self.assertRaises(helper.ConcurrentDeploy):
                self.activate()
        self.assertEqual(self.launch.stops, 0)
        self.assertEqual(self.status()["state"], "prepared")

    def test_claim_release_never_removes_another_owner(self):
        Path(self.manifest.active_path).write_text("other")
        self.assertFalse(helper.release_claim(self.manifest))
        self.assertEqual(Path(self.manifest.active_path).read_text(), "other")

    def test_new_helper_refuses_old_manifest_without_mutation(self):
        manifest_path = self.root / "manifest.json"
        data = dataclasses.asdict(self.manifest) | {"manifest_version": 1}
        manifest_path.write_text(json.dumps(data))
        status_before = Path(self.manifest.status_path).read_bytes()
        with self.assertRaisesRegex(helper.ActivationError, "unsupported deployment manifest"):
            helper.Manifest.load(manifest_path)
        self.assertEqual(json.loads(manifest_path.read_text()), data)
        self.assertEqual(Path(self.manifest.status_path).read_bytes(), status_before)

    def test_manifest_validates_plist_source_and_identity_bindings(self):
        cases = [
            {"source_commit": "b" * 40},
            {"source_kind": "prepared_artifact"},
            {"source_kind": "published_release", "release_tag": "v1.0", "release_commit": "b" * 40},
            {"helper_label": self.manifest.label},
            {"target_binary": self.manifest.candidate_binary},
            {"health_url": "http://user:secret@localhost/api/version"},
        ]
        for replacement in cases:
            with self.subTest(replacement=replacement), self.assertRaises(helper.ActivationError):
                helper.validate_manifest_identities(dataclasses.replace(self.manifest, **replacement))
        path = Path(self.manifest.candidate_plist)
        plist = plistlib.loads(path.read_bytes())
        plist["ProgramArguments"] = ["/incorrect/binary"]
        path.write_bytes(plistlib.dumps(plist))
        self.manifest = dataclasses.replace(self.manifest, candidate_plist_sha256=helper.sha256(path))
        self.assertEqual(self.activate(), "precondition_failed")
        self.assertEqual(self.launch.stops, 0)

    def test_committed_transaction_replay_preserves_retained_recovery_artifacts(self):
        self.assertEqual(self.activate(), "committed")
        proof_path = self.root / "status.proof.json"
        proof = json.loads(proof_path.read_text())
        paths = [self.saved_previous, Path(proof["backup"]["backup_path"]), proof_path,
                 Path(self.manifest.status_path), self.root / "previous.plist", self.root / "events"]
        before = {path: path.read_bytes() for path in paths}
        with self.assertRaises(helper.ConcurrentDeploy):
            self.activate()
        Path(self.manifest.active_path).write_text(self.manifest.transaction_id)
        with self.assertRaisesRegex(helper.ActivationError, "fresh prepared"):
            self.activate()
        self.assertEqual({path: path.read_bytes() for path in paths}, before)
        self.assertEqual(self.launch.stops, 1)
        self.assertEqual(self.launch.pid, 99)
        self.assertEqual(self.launch.starts, [self.manifest.candidate_plist])

    def test_replaying_failed_transaction_is_refused(self):
        helper.write_status(self.manifest, "failed", failure="interrupted")
        with self.assertRaisesRegex(helper.ActivationError, "fresh prepared"):
            self.activate()
        self.assertEqual(self.launch.stops, 0)

    def test_health_verification_requires_exact_sha(self):
        self.manifest = dataclasses.replace(self.manifest, health_timeout_secs=0.5)
        with mock.patch.object(helper, "fetch_identity", return_value=helper.Identity("1.0", "a" * 12)), \
             mock.patch.object(helper.time, "monotonic", side_effect=[0, 0.1, 0.6]), \
             mock.patch.object(helper.time, "sleep"):
            with self.assertRaisesRegex(helper.ActivationError, "exact candidate health"):
                helper.wait_for_identity(self.manifest)

    def test_launchctl_absence_requires_recognized_diagnostic(self):
        missing = subprocess.CompletedProcess([], 113, "", 'Could not find service "test.phoenix" in domain gui/' + str(os.getuid()))
        with mock.patch.object(helper.subprocess, "run"):
            self.assertEqual(helper.Launchctl(self.manifest, run=lambda *a, **kw: missing).inspect(), ("not_loaded", None))
        denied = subprocess.CompletedProcess([], 1, "", "permission denied")
        with self.assertRaisesRegex(helper.ActivationError, "could not establish"):
            helper.Launchctl(self.manifest, run=lambda *a, **kw: denied).inspect()


if __name__ == "__main__":
    unittest.main()
