"""Opt-in guest payload export; no release downloads or executable invocation."""
from contextlib import closing, ExitStack
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import sqlite3
import stat
import sys
import tempfile
import unittest
from unittest.mock import patch


FIXTURES = Path(__file__).resolve().parents[2] / "docs/qa/systemd-prefix65-to201"
sys.path.insert(0, str(FIXTURES))
try:
    spec = importlib.util.spec_from_file_location("prefix65_rehearse", FIXTURES / "rehearse.py")
    rehearse = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(rehearse)
finally:
    sys.path.remove(str(FIXTURES))


class GuestExportTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = Path(self.tmp.name)
        self.destination = self.root / "export"
        self.old = self.root / "old"
        self.new = self.root / "new"
        self.old.write_bytes(b"test-only-old")
        self.new.write_bytes(b"test-only-new")
        self.db_path = self.root / "fixture.db"
        self.ledger = [(v, f"migration_{v}") for v in range(1, 66)]
        self.db = sqlite3.connect(self.db_path)
        self.addCleanup(self.db.close)
        self.db.execute("PRAGMA journal_mode=WAL")
        self.db.execute("CREATE TABLE _migrations(version INTEGER, name TEXT)")
        self.db.executemany("INSERT INTO _migrations VALUES (?, ?)", self.ledger)
        self.db.execute("CREATE TABLE conversations(id TEXT)")
        self.db.execute("INSERT INTO conversations VALUES (?)", (rehearse.EXPECTED_FIXTURE["conversation_id"],))
        self.db.commit()
        for name, value in {
            "OLD_LINUX_SHA256": hashlib.sha256(self.old.read_bytes()).hexdigest(),
            "NEW_LINUX_SHA256": hashlib.sha256(self.new.read_bytes()).hexdigest(),
            "OLD_LINUX_SIZE": self.old.stat().st_size,
            "NEW_LINUX_SIZE": self.new.stat().st_size,
        }.items():
            mock = patch.object(rehearse, name, value)
            mock.start()
            self.addCleanup(mock.stop)
        for name, value in (("system", "Linux"), ("machine", "x86_64")):
            mock = patch.object(rehearse.platform, name, return_value=value)
            mock.start()
            self.addCleanup(mock.stop)
        mock = patch.object(rehearse, "run", return_value="test-source-commit")
        self.run = mock.start()
        self.addCleanup(mock.stop)

    def export(self):
        rehearse.export_guest_input(
            self.destination, self.old, self.new, self.db_path, self.ledger,
            json.dumps({**rehearse.OLD_IDENTITY, "credential": "must-not-export"}),
            json.dumps(rehearse.NEW_IDENTITY),
        )

    def test_private_allowlisted_export_uses_wal_backup_and_manifest_hashes(self):
        with patch.dict(os.environ, {"SECRET_TOKEN": "must-not-export"}):
            self.export()
        self.assertEqual({p.name for p in self.destination.iterdir()}, {
            "phoenix_ide_old", "phoenix_ide_rc38", "schema65.sqlite", "manifest.json",
        })
        self.assertEqual(stat.S_IMODE(self.destination.stat().st_mode), 0o700)
        manifest_text = (self.destination / "manifest.json").read_text()
        self.assertNotIn("must-not-export", manifest_text)
        manifest = json.loads(manifest_text)
        self.assertEqual(manifest["source_commit"], "test-source-commit")
        self.assertEqual(manifest["database"]["ledger"], [{"version": v, "name": n} for v, n in self.ledger])
        for name, record in manifest["releases"].items():
            self.assertEqual(record["sha256"], hashlib.sha256((self.destination / name).read_bytes()).hexdigest())
            self.assertEqual(stat.S_IMODE((self.destination / name).stat().st_mode), 0o700)
        snapshot = self.destination / "schema65.sqlite"
        self.assertEqual(manifest["database"]["sha256"], hashlib.sha256(snapshot.read_bytes()).hexdigest())
        self.assertEqual(stat.S_IMODE(snapshot.stat().st_mode), 0o600)
        with closing(sqlite3.connect(snapshot)) as db:
            self.assertEqual(db.execute("SELECT version, name FROM _migrations ORDER BY version").fetchall(), self.ledger)
            self.assertEqual(db.execute("SELECT COUNT(*) FROM conversations").fetchone(), (1,))
        for name, sha in manifest["fixture_source_sha256"].items():
            self.assertEqual(sha, hashlib.sha256((FIXTURES / name).read_bytes()).hexdigest())

    def test_accepts_empty_directory_and_makes_it_private(self):
        self.destination.mkdir(mode=0o755)
        self.export()
        self.assertEqual(stat.S_IMODE(self.destination.stat().st_mode), 0o700)

    def test_rejects_nonempty_directory_without_overwrite(self):
        self.destination.mkdir()
        sentinel = self.destination / "keep"
        sentinel.write_text("keep")
        with self.assertRaisesRegex(RuntimeError, "new or empty"):
            self.export()
        self.assertEqual(sentinel.read_text(), "keep")

    def test_rejects_symlink_directory(self):
        self.destination.symlink_to(self.root, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "symlink"):
            self.export()

    def test_rejects_wrong_platform_before_export_or_download(self):
        for system, machine in (("Darwin", "arm64"), ("Linux", "aarch64")):
            with self.subTest(system=system, machine=machine), patch.object(rehearse.platform, "system", return_value=system), patch.object(rehearse.platform, "machine", return_value=machine):
                with patch.dict(os.environ, {"PHOENIX_PREFIX65_GUEST_INPUT": str(self.destination)}):
                    with self.assertRaises(SystemExit):
                        rehearse.main()
                with self.assertRaisesRegex(RuntimeError, "native Linux"):
                    self.export()
        self.run.assert_not_called()
        self.assertFalse(self.destination.exists())

    def test_main_exports_only_when_opted_in_before_candidate_migration(self):
        for enabled in (False, True):
            with self.subTest(enabled=enabled), ExitStack() as stack:
                events = []
                environment = {"PHOENIX_PREFIX65_EVIDENCE": str(self.root / "evidence.json")}
                if enabled:
                    environment["PHOENIX_PREFIX65_GUEST_INPUT"] = str(self.destination)
                stack.enter_context(patch.dict(os.environ, environment, clear=True))
                stack.enter_context(patch.object(rehearse.shutil, "which", return_value="gh"))
                stack.enter_context(patch.object(rehearse, "fetch_asset", return_value={}))
                stack.enter_context(patch.object(rehearse, "registry", return_value=(self.ledger, "registry-sha")))
                stack.enter_context(patch.object(rehearse, "assert_identity", return_value=json.dumps(rehearse.NEW_IDENTITY)))
                def populate(path, ledger):
                    path.parent.mkdir(parents=True, exist_ok=True)
                    path.write_bytes(b"mocked database for main control-flow test")
                stack.enter_context(patch.object(rehearse, "populate_fixture", side_effect=populate))
                stack.enter_context(patch.object(rehearse, "validate_result", return_value=list(range(1, 66))))
                stack.enter_context(patch.object(rehearse, "run_failure_case", return_value={}))
                exporter = stack.enter_context(patch.object(rehearse, "export_guest_input", side_effect=lambda *args: events.append("export")))
                stack.enter_context(patch.object(rehearse, "run", side_effect=lambda args, **kwargs: events.append("candidate" if "/new/" in args[0] else "other") or "source-commit"))
                stack.enter_context(patch("builtins.print"))
                rehearse.main()
                if enabled:
                    exporter.assert_called_once()
                    self.assertLess(events.index("export"), events.index("candidate"))
                else:
                    exporter.assert_not_called()

    def test_rejects_binary_pin_mismatch(self):
        self.old.write_bytes(b"not pinned")
        with self.assertRaisesRegex(RuntimeError, "pin mismatch"):
            self.export()

    def test_rejects_migrated_database(self):
        self.db.execute("INSERT INTO _migrations VALUES (66, 'later')")
        self.db.commit()
        with self.assertRaisesRegex(RuntimeError, "schema-65 ledger"):
            self.export()

    def test_rejects_unpopulated_database(self):
        self.db.execute("DELETE FROM conversations")
        self.db.commit()
        with self.assertRaisesRegex(RuntimeError, "populated synthetic fixture"):
            self.export()


if __name__ == "__main__":
    unittest.main()
