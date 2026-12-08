from contextlib import closing
import hashlib
import importlib.util
import json
import re
import sqlite3
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import MagicMock, patch

SCRIPT = Path(__file__).resolve().parents[2] / "docs/qa/systemd-prefix65-to202/runtime_guest.py"
spec = importlib.util.spec_from_file_location("runtime_guest", SCRIPT)
guest = importlib.util.module_from_spec(spec)
spec.loader.exec_module(guest)


class ApprovedPinsRealInputTests(unittest.TestCase):
    def test_private_seed_changes_only_three_models_and_matches_typed_main_catalog(self):
        original = guest.approved_seed(SCRIPT.with_name('runtime_fixture.sql'))
        private = guest.private_seed({'catalog': 'current-main'})
        self.assertEqual(private.count(b"'claude-sonnet-5-5'"), 3)
        self.assertEqual(private.replace(b"'claude-sonnet-5-5'", b"'claude-sonnet-4-6'"), original)
        self.assertEqual(hashlib.sha256(original).hexdigest(), guest.SEED_SQL_SHA256)
        root = SCRIPT.parents[3]
        ids = (root / 'crates/phoenix-core/src/builtin_models.rs').read_text()
        source = (root / 'crates/phoenix-llm/src/models.rs').read_text()
        self.assertIn('ClaudeSonnet55 => "claude-sonnet-5-5"', ids)
        declaration = source.split('BuiltinModelId::ClaudeSonnet55 => ModelSpec {', 1)[1].split('\n        },', 1)[0]
        self.assertIn('backend: ModelBackend::Anthropic,', declaration)
        self.assertIn('max_output_tokens: 128_000,', declaration)
        self.assertIn('default_request_name: model.as_str().into(),', declaration)
        for plan in ({}, {'catalog': 'rc39'}, {'catalog': 'gpt-6.2-sol'}):
            with self.assertRaisesRegex(RuntimeError, 'current-main'):
                guest.private_seed(plan)

    def test_private_seed_cli_is_offline_exclusive_and_private(self):
        with tempfile.TemporaryDirectory() as tmp:
            plan, output = Path(tmp) / 'plan.json', Path(tmp) / 'seed.sql'
            plan.write_text(json.dumps({'catalog': 'current-main'}))
            argv = ['runtime_guest.py', 'private-seed', '--plan', str(plan), '--output', str(output)]
            with patch.object(guest.sys, 'argv', argv), patch.object(guest, 'guest_guard') as guard, \
                    patch.object(guest.subprocess, 'run') as process:
                guest.main()
                self.assertEqual(output.read_bytes(), guest.private_seed({'catalog': 'current-main'}))
                self.assertEqual(output.stat().st_mode & 0o777, 0o600)
                with self.assertRaises(FileExistsError):
                    guest.main()
                guard.assert_not_called()
                process.assert_not_called()

    def test_fixture_models_have_declared_output_limit_in_exact_rc39_source(self):
        rc39 = "259791e33667eccdebf741d3d3f7ffdf54b77a09"
        binding = json.loads(SCRIPT.with_name("release-binding.json").read_text())
        self.assertEqual(binding["git_sha"], rc39)
        self.assertEqual(binding["version"], "0.13.2-rc.39")
        source = subprocess.run(
            ["git", "show", f"{rc39}:crates/phoenix-llm/src/models.rs"],
            cwd=SCRIPT.parents[3], check=True, capture_output=True, text=True,
        ).stdout
        seed = guest.approved_seed(SCRIPT.with_name("runtime_fixture.sql")).decode()
        models = re.findall(r"'([^']+)',\s*'phoenix-native'", seed)
        self.assertEqual(models, ["claude-sonnet-4-6"] * 3)
        for model in set(models):
            with self.subTest(model=model):
                declarations = re.findall(
                    r'ModelSpec\s*\{\s*id:\s*"' + re.escape(model)
                    + r'"\.into\(\),(.*?)\n        \},', source, re.DOTALL)
                self.assertEqual(len(declarations), 1)
                declaration = declarations[0]
                self.assertIn("backend: ModelBackend::Anthropic,", declaration)
                self.assertIn("source: ModelSource::BuiltIn,", declaration)
                self.assertIn(f'default_request_name: "{model}".into(),', declaration)
                limit = re.search(r"max_output_tokens:\s*([\d_]+),", declaration)
                self.assertIsNotNone(limit)
                self.assertEqual(int(limit[1].replace("_", "")), 128_000)

    def test_checked_in_binding_and_retained_manifests_supply_exact_genuine201_ledger(self):
        binary_sha, approved, prefix65, prefix201 = guest.approved_pins(
            SCRIPT.with_name("release-binding.json"))
        source201 = json.loads(guest.SOURCE201_MANIFEST.read_text())
        historical_pin = json.loads((guest.BASELINE.parent / "lifecycle-550f4a833"
                                     / "test-only-binding.json").read_text())
        self.assertEqual(binary_sha, guest.FROZEN201_SHA256)
        self.assertEqual(source201["identity"]["git_sha"], guest.SOURCE)
        self.assertEqual(source201["binary_sha256"], binary_sha)
        self.assertEqual(guest.digest(guest.SOURCE201_MANIFEST), guest.SOURCE201_MANIFEST_SHA256)
        self.assertIn(guest.SOURCE201_MANIFEST_SHA256 + "  ./candidate-metadata.json",
                      (guest.BASELINE / "receipts.sha256").read_text())
        self.assertEqual(prefix201, source201["ledger"])
        self.assertEqual(prefix201, historical_pin["metadata"]["ledger"])
        self.assertEqual(len(prefix201), 198)
        self.assertEqual(prefix201[-1], [201, "conversation_access_plan"])
        self.assertEqual(prefix201[:len(prefix65)], prefix65)
        self.assertEqual(approved["ledger"][:-1], prefix201)

    def test_source201_metadata_digest_is_enforced(self):
        with tempfile.TemporaryDirectory() as temp:
            manifest = Path(temp) / "candidate-metadata.json"
            manifest.write_bytes(guest.SOURCE201_MANIFEST.read_bytes() + b"\n")
            with patch.object(guest, "SOURCE201_MANIFEST", manifest):
                with self.assertRaisesRegex(RuntimeError, "database metadata digest mismatch"):
                    guest.approved_pins(SCRIPT.with_name("release-binding.json"))

    def test_source201_metadata_must_bind_same_source_and_binary(self):
        original = json.loads(guest.SOURCE201_MANIFEST.read_text())
        for field in ("source", "binary"):
            with self.subTest(field=field), tempfile.TemporaryDirectory() as temp:
                metadata = json.loads(json.dumps(original))
                if field == "source":
                    metadata["identity"]["git_sha"] = "0" * 40
                else:
                    metadata["binary_sha256"] = "0" * 64
                manifest = Path(temp) / "candidate-metadata.json"
                manifest.write_text(json.dumps(metadata))
                with patch.object(guest, "SOURCE201_MANIFEST", manifest), patch.object(
                        guest, "SOURCE201_MANIFEST_SHA256", guest.digest(manifest)):
                    with self.assertRaisesRegex(RuntimeError, "metadata source/binary mismatch"):
                        guest.approved_pins(SCRIPT.with_name("release-binding.json"))


class RuntimeFixtureExporterTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.root = Path(self.temp.name).resolve()
        self.data_dir = self.root / "isolated"
        self.plan = self.root / "plan.json"
        self.plan_obj = {
            "spawning_parent": "parent", "successor": "successor", "child": "child",
            "prior_run": "prior-run", "instruction": "synthetic instruction",
            "kickoff": "synthetic kickoff", "result": "synthetic result", "call_id": "continue-call",
        }
        self.plan.write_text(json.dumps(self.plan_obj))
        self.seed = self.root / "seed.sql"
        self.seed.write_text("""
          INSERT INTO conversations (id, product_conversation_id, parent_conversation_id)
            VALUES ('parent','product',NULL);
          BEGIN;
          PRAGMA defer_foreign_keys=ON;
          INSERT INTO conversations (id, product_conversation_id, parent_conversation_id)
            VALUES ('successor','product',NULL);
          INSERT INTO conversations (id, product_conversation_id, parent_conversation_id)
            VALUES ('child','product','parent');
          UPDATE conversations SET continued_in_conv_id='successor' WHERE id='parent';
          COMMIT;
          UPDATE conversations SET state='{"type":"completed","result":"Synthetic accepted child result marker."}' WHERE id='child';
          INSERT INTO sub_agent_batches
            (batch_id, parent_conversation_id, parallel_work_qualified, admitted_at_unix_micros)
            VALUES ('prior-batch','parent',0,10);
          INSERT INTO messages(message_id,conversation_id,sequence_id,message_type,content,created_at)
            VALUES
              ('submit-message','child',1,'agent',
               '[{"type":"tool_use","id":"submit-id","name":"submit_result","input":{"result":"Synthetic accepted child result marker."}}]',
               '2026-01-01T00:00:00Z'),
              ('submit-receipt','child',2,'tool',
               '{"tool_use_id":"submit-id","content":"Sub-agent result recorded.","is_error":false}',
               '2026-01-01T00:00:01Z');
          INSERT INTO sub_agent_runs
            (child_conversation_id, run_id, batch_id, ordinal, execution_authority,
             max_turns, timeout_millis, terminal_cause, terminal_at_unix_micros,
             parent_accepted_at_unix_micros)
            VALUES ('child','prior-run','prior-batch',0,'read_only',5,1000,
                    'submit_result',20,30);
        """)
        self.source_dir = self.root / "source65"
        self.source_dir.mkdir()
        self.source65 = self.source_dir / "schema65.sqlite"
        self.prefix65 = [[v, f"migration_{v}"] for v in range(1, 66)]
        with closing(sqlite3.connect(self.source65)) as db, db:
            db.execute("CREATE TABLE _migrations(version INTEGER PRIMARY KEY, name TEXT NOT NULL)")
            db.executemany("INSERT INTO _migrations VALUES (?, ?)", self.prefix65)
            db.execute("""CREATE TABLE conversations (
                id TEXT PRIMARY KEY,
                product_conversation_id TEXT NOT NULL,
                parent_conversation_id TEXT REFERENCES conversations(id),
                continued_in_conv_id TEXT REFERENCES conversations(id),
                state TEXT NOT NULL DEFAULT '{}'
            )""")
            db.execute("""CREATE TABLE sub_agent_batches (
                batch_id TEXT PRIMARY KEY,
                parent_conversation_id TEXT NOT NULL REFERENCES conversations(id),
                parallel_work_qualified INTEGER NOT NULL,
                admitted_at_unix_micros INTEGER NOT NULL
            )""")
            db.execute("""CREATE TABLE messages (
                message_id TEXT PRIMARY KEY,
                conversation_id TEXT NOT NULL REFERENCES conversations(id),
                sequence_id INTEGER NOT NULL,
                message_type TEXT NOT NULL,
                content TEXT NOT NULL,
                created_at TEXT NOT NULL
            )""")
            db.execute("""CREATE TABLE sub_agent_runs (
                child_conversation_id TEXT PRIMARY KEY REFERENCES conversations(id),
                run_id TEXT UNIQUE NOT NULL,
                batch_id TEXT NOT NULL REFERENCES sub_agent_batches(batch_id),
                ordinal INTEGER NOT NULL,
                execution_authority TEXT NOT NULL,
                max_turns INTEGER NOT NULL,
                timeout_millis INTEGER NOT NULL,
                terminal_cause TEXT,
                terminal_at_unix_micros INTEGER,
                parent_accepted_at_unix_micros INTEGER
            )""")
        self.source_manifest = self.source_dir / "manifest.json"
        manifest = json.loads(guest.SOURCE65_MANIFEST.read_text())
        manifest["database"] = {"file": self.source65.name, "sha256": guest.digest(self.source65),
                                "ledger": [dict(version=v, name=n) for v, n in self.prefix65]}
        self.source_manifest.write_text(json.dumps(manifest))
        self.archived_manifest = self.root / "archived-manifest.json"
        self.archived_manifest.write_text(json.dumps(manifest))
        self.source_sha = guest.digest(self.source65)
        self.binary = self.root / "frozen201"
        self.binary.write_bytes(b"test-only pinned frozen201 fixture")
        self.binary.chmod(0o700)
        self.binding = self.root / "binding.json"
        self.binding.write_text("{}")

    def tearDown(self):
        self.temp.cleanup()

    def fake_migrate(self, process_args, **kwargs):
        self.assertEqual(process_args, [str(self.binary.resolve()), "--migrate-only"])
        db_path = Path(kwargs["env"]["PHOENIX_DB_PATH"])
        with closing(sqlite3.connect(db_path)) as db, db:
            db.executemany("INSERT INTO _migrations VALUES (?, ?)",
                           [(v, "conversation_access_plan" if v == 201 else f"migration_{v}")
                            for v in range(66, 202) if v not in {99, 154, 157}])
        return type("Completed", (), {"returncode": 0, "stdout": b"migration fixture", "stderr": b""})()

    def approved(self):
        ledger = [[v, "conversation_access_plan" if v == 201 else f"migration_{v}"]
                  for v in range(1, 202) if v not in {99, 154, 157}]
        return guest.FROZEN201_SHA256, {"ledger": ledger}, self.prefix65, ledger

    def configure(self, mock_seed=True):
        patches = [
            patch.object(guest, "guest_guard"),
            patch.object(guest, "approved_pins", side_effect=lambda _: self.approved()),
            patch.object(guest, "FROZEN201_SHA256", guest.digest(self.binary)),
            patch.object(guest.subprocess, "run", side_effect=self.fake_migrate),
            patch.object(guest, "SOURCE65_SHA256", self.source_sha),
            patch.object(guest, "SOURCE65_MANIFEST", self.archived_manifest),
        ]
        if mock_seed:
            patches.append(patch.object(guest, "approved_seed", side_effect=lambda path: path.read_bytes()))
        mocks = []
        for p in patches:
            mocks.append(p.start())
            self.addCleanup(p.stop)
        return mocks[3]

    def test_guard_precedes_only_exact_frozen201_migration_only_subprocess(self):
        process_mock = self.configure()
        order = []
        guest.guest_guard.side_effect = lambda: order.append("guard")
        process_mock.side_effect = lambda *a, **kw: (order.append("process") or self.fake_migrate(*a, **kw))
        guest.export_fixture(self.source65, self.binary, self.data_dir,
                             self.plan, self.seed, self.binding)
        self.assertEqual(order, ["guard", "process"])
        self.assertEqual(process_mock.call_args_list[0].args[0], [str(self.binary.resolve()), "--migrate-only"])

    def test_failed_guard_precedes_seed_read_or_any_process(self):
        process = self.configure()
        guest.guest_guard.side_effect = RuntimeError("not an authorized guest")
        with self.assertRaisesRegex(RuntimeError, "not an authorized guest"):
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, self.binding)
        guest.approved_seed.assert_not_called()
        guest.approved_pins.assert_not_called()
        process.assert_not_called()
        self.assertFalse(self.data_dir.exists())

    def test_export_receipt_and_marker_are_bound_to_private_outputs(self):
        self.configure()
        result = guest.export_fixture(self.source65, self.binary, self.data_dir,
                                      self.plan, self.seed, self.binding)
        receipt = self.data_dir / "synthetic-fixture-receipt.json"
        marker = self.data_dir / ".phoenix-runtime-probe-isolated"
        database = self.data_dir / "runtime.sqlite"
        backup = self.data_dir / "runtime201-before-fixture-seed.sqlite"
        self.assertEqual(result["format"], "phoenix-synthetic-runtime-fixture-v1")
        self.assertEqual(result["genuine201"]["binary_sha256"], guest.digest(self.binary))
        self.assertNotIn("source_commit", result["schema65"])
        self.assertEqual(result["ledger"][-1], [201, "conversation_access_plan"])
        self.assertEqual(json.loads(marker.read_text())["receipt_sha256"], guest.digest(receipt))
        self.assertEqual(json.loads(receipt.read_text())["database"], str(database))
        for path in (receipt, marker, database, backup):
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
        self.assertEqual(guest.ledger(database), guest.ledger(backup))

    def test_seed_without_explicit_submission_receipt_is_rejected(self):
        self.configure()
        guest.export_fixture(self.source65, self.binary, self.data_dir,
                             self.plan, self.seed, self.binding)
        database = self.data_dir / "runtime.sqlite"
        with closing(sqlite3.connect(database)) as db, db:
            db.execute("DELETE FROM messages WHERE message_id='submit-receipt'")
        with self.assertRaisesRegex(RuntimeError, "submit_result call, receipt, and terminal outcome agree"):
            guest.validate_seed(database, self.plan_obj)

    def test_refuses_non_pinned_binary_before_migration(self):
        self.configure()
        self.binary.write_bytes(b"candidate202 impostor")
        with self.assertRaisesRegex(RuntimeError, "exact frozen201 artifact"):
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, self.binding)
        self.assertFalse(self.data_dir.exists())

    def test_rejects_source65_digest_mismatch_before_subprocess(self):
        process_mock = self.configure()
        self.source65.write_bytes(self.source65.read_bytes() + b"tampered")
        with self.assertRaisesRegex(RuntimeError, "source65 digest/ledger mismatch"):
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, self.binding)
        process_mock.assert_not_called()
        self.assertFalse(self.data_dir.exists())

    def test_relabelled_populated_source_is_rejected_before_migration_or_output(self):
        process = self.configure()
        with closing(sqlite3.connect(self.source65)) as db, db:
            db.execute("INSERT INTO conversations(id,product_conversation_id,state) "
                       "VALUES ('private-conversation','private-product','private user data')")
        manifest = json.loads(self.source_manifest.read_text())
        manifest["database"]["sha256"] = guest.digest(self.source65)
        manifest["synthetic_fixture"] = True
        self.source_manifest.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(RuntimeError, "exact archived synthetic export required"):
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, self.binding)
        process.assert_not_called()
        self.assertFalse(self.data_dir.exists())

    def test_source_sidecars_are_rejected_before_migration(self):
        process = self.configure()
        for suffix in ("-wal", "-shm", "-journal"):
            with self.subTest(suffix=suffix):
                sidecar = self.source65.with_name(self.source65.name + suffix)
                sidecar.write_bytes(b"unapproved source sidecar")
                try:
                    with self.assertRaisesRegex(RuntimeError, "without sidecars"):
                        guest.export_fixture(self.source65, self.binary, self.data_dir,
                                             self.plan, self.seed, self.binding)
                    process.assert_not_called()
                    self.assertFalse(self.data_dir.exists())
                finally:
                    sidecar.unlink()

    def test_staged_provenance_must_match_archived_fixture_sources(self):
        process = self.configure()
        manifest = json.loads(self.source_manifest.read_text())
        manifest["fixture_source_sha256"]["fixture65.py"] = "unreviewed"
        self.source_manifest.write_text(json.dumps(manifest))
        with self.assertRaisesRegex(RuntimeError, "staged synthetic provenance required"):
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, self.binding)
        process.assert_not_called()
        self.assertFalse(self.data_dir.exists())

    def test_archived_synthetic_source_pin_matches_checked_in_receipt(self):
        archived = json.loads(guest.SOURCE65_MANIFEST.read_text())
        self.assertEqual(archived["database"]["sha256"], guest.SOURCE65_SHA256)
        self.assertTrue(archived["synthetic_fixture"])
        self.assertEqual(archived["releases"]["phoenix_ide_old"]["sha256"], guest.SCHEMA65_SHA256)

    def test_checked_in_sql_is_passed_without_outer_transaction(self):
        payload = guest.approved_seed(SCRIPT.with_name("runtime_fixture.sql"))
        sql = payload.decode("utf-8")
        self.assertIn("BEGIN;\nPRAGMA defer_foreign_keys = ON;", sql)
        self.assertIn("COMMIT;", sql)
        connection = MagicMock()
        connection.in_transaction = False
        with patch.object(guest.sqlite3, "connect", return_value=connection):
            guest.apply_seed(self.source65, sql)
        connection.execute.assert_called_once_with("PRAGMA foreign_keys=ON")
        connection.executescript.assert_called_once_with(sql)
        connection.close.assert_called_once_with()

    def test_sqlite_backup_copies_wal_contents_and_closes_connections(self):
        source = self.root / "wal-source.sqlite"
        destination = self.root / "wal-copy.sqlite"
        with closing(sqlite3.connect(source)) as db:
            db.execute("PRAGMA journal_mode=WAL")
            db.execute("CREATE TABLE items(value TEXT NOT NULL)")
            db.execute("INSERT INTO items VALUES ('committed in WAL')")
            db.commit()
            self.assertTrue(source.with_name(source.name + "-wal").exists())
            connections, tracking = self.track_connections()
            with tracking:
                guest.sqlite_backup(source, destination)
            self.assertEqual(len(connections), 2)
            self.assert_closed(connections)
        with closing(sqlite3.connect(destination)) as db:
            self.assertEqual(db.execute("SELECT value FROM items").fetchone()[0], "committed in WAL")
            self.assertEqual(db.execute("PRAGMA journal_mode").fetchone()[0].lower(), "delete")

    def track_connections(self):
        connections = []
        connect = sqlite3.connect

        def tracked(*args, **kwargs):
            db = connect(*args, **kwargs)
            connections.append(db)
            return db

        return connections, patch.object(guest.sqlite3, "connect", side_effect=tracked)

    def assert_closed(self, connections):
        self.assertTrue(connections)
        for db in connections:
            with self.assertRaisesRegex(sqlite3.ProgrammingError, "closed database"):
                db.execute("SELECT 1")

    def test_export_closes_all_connections(self):
        self.configure()
        connections, tracking = self.track_connections()
        with tracking:
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, self.binding)
        self.assert_closed(connections)

    def test_readers_close_on_validation_errors(self):
        for reader, error in ((lambda: guest.ledger(self.binary), sqlite3.DatabaseError),
                              (lambda: guest.validate_seed(self.source65, self.plan_obj), RuntimeError)):
            connections, tracking = self.track_connections()
            with tracking, self.assertRaises(error):
                reader()
            self.assert_closed(connections)

    def test_current_main_cannot_silently_retarget_published_export(self):
        process = self.configure()
        self.plan.write_text(json.dumps(dict(self.plan_obj, catalog='current-main')))
        with self.assertRaisesRegex(RuntimeError, 'RC39-only'):
            guest.export_fixture(self.source65, self.binary, self.data_dir,
                                 self.plan, self.seed, SCRIPT.with_name('release-binding.json'))
        self.assertFalse(self.data_dir.exists())
        guest.guest_guard.assert_called_once_with()
        guest.approved_seed.assert_not_called()
        process.assert_not_called()

    def test_approved_seed_is_exact_checked_in_bytes(self):
        payload = SCRIPT.with_name("runtime_fixture.sql").read_bytes()
        self.assertEqual(hashlib.sha256(payload).hexdigest(), guest.SEED_SQL_SHA256)
        self.seed.write_bytes(payload)
        with patch.object(Path, "read_bytes", autospec=True, return_value=payload) as read:
            self.assertEqual(guest.approved_seed(self.seed), payload)
        read.assert_called_once_with(self.seed)

    def test_export_uses_and_hashes_the_same_seed_bytes_even_if_file_changes(self):
        self.configure()
        payload = self.seed.read_bytes()

        def approve(path):
            path.write_text("ATTACH DATABASE '/unapproved' AS other;")
            return payload

        guest.approved_seed.side_effect = approve
        result = guest.export_fixture(self.source65, self.binary, self.data_dir,
                                      self.plan, self.seed, self.binding)
        guest.approved_seed.assert_called_once_with(self.seed)
        self.assertEqual(result["fixture"]["seed_sql_sha256"], hashlib.sha256(payload).hexdigest())

    def test_rejects_unapproved_sql_before_subprocess_or_writes(self):
        process = self.configure(mock_seed=False)
        outside = self.root / "outside.sqlite"
        for sql in ("DELETE FROM _migrations;", f"ATTACH DATABASE '{outside}' AS other;",
                    SCRIPT.with_name("runtime_fixture.sql").read_text() + "\n-- modified"):
            with self.subTest(sql=sql):
                self.seed.write_text(sql)
                before = {p: p.read_bytes() for p in self.root.rglob("*") if p.is_file()}
                with self.assertRaisesRegex(RuntimeError, "exact checked-in runtime_fixture.sql"):
                    guest.export_fixture(self.source65, self.binary, self.data_dir,
                                         self.plan, self.seed, self.binding)
                process.assert_not_called()
                self.assertFalse(self.data_dir.exists())
                self.assertFalse(outside.exists())
                self.assertEqual(before, {p: p.read_bytes() for p in self.root.rglob("*") if p.is_file()})


if __name__ == "__main__":
    unittest.main()
