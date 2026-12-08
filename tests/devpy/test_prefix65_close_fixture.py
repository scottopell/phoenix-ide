"""Exercise fixture DML against unmodified historical Close DDL, never current DDL.

The non-Close scaffold supplies only the external columns used by migration 64;
the native release rehearsal independently exercises the complete schema 65.
"""
import importlib.util
from pathlib import Path
import re
import sqlite3
import subprocess
import unittest
from unittest.mock import patch


ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "docs/qa/systemd-prefix65-to201/fixture65_close.py"
HISTORICAL = "1055d42c5c28e146676c789e6ddc8fb6486ecba9"
spec = importlib.util.spec_from_file_location("prefix65_close_fixture", SOURCE)
fixture = importlib.util.module_from_spec(spec)
spec.loader.exec_module(fixture)


class CloseFixtureTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        source = subprocess.run(
            ["git", "show", f"{HISTORICAL}:crates/phoenix-db/src/migrations.rs"],
            cwd=ROOT, check=True, capture_output=True, text=True, timeout=30,
        ).stdout
        cls.ddl = re.search(r'const MIGRATION_064: &str = r"(.*?)\n";', source, re.S).group(1)

    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.addCleanup(self.db.close)
        self.db.executescript("""
            PRAGMA foreign_keys=ON;
            CREATE TABLE work_scopes (
                id TEXT PRIMARY KEY, authority_kind TEXT NOT NULL,
                lifecycle TEXT NOT NULL DEFAULT 'active',
                environment_kind TEXT NOT NULL DEFAULT 'none', cwd TEXT, worktree_path TEXT,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
            );
            CREATE TABLE conversations (
                id TEXT PRIMARY KEY, work_scope_id TEXT REFERENCES work_scopes(id),
                continued_in_conv_id TEXT REFERENCES conversations(id), parent_conversation_id TEXT,
                user_initiated INTEGER NOT NULL DEFAULT 1, state TEXT, state_kind TEXT,
                runtime_role TEXT NOT NULL DEFAULT 'user', coordinator_head INTEGER NOT NULL DEFAULT 0,
                archived INTEGER NOT NULL DEFAULT 0, state_updated_at TEXT, created_at TEXT, updated_at TEXT
            );
            CREATE TABLE conversation_creation_jobs (
                conversation_id TEXT NOT NULL, status TEXT NOT NULL, deletion_requested_at TEXT
            );
        """)
        self.db.executescript(self.ddl)
        self.db.execute(
            "INSERT INTO work_scopes (id, authority_kind, created_at, updated_at) VALUES (?, 'work', ?, ?)",
            (fixture.SCOPE_ID, fixture.NOW, fixture.NOW),
        )
        self.db.execute(
            "INSERT INTO conversations (id, work_scope_id, state_kind) VALUES (?, ?, 'idle')",
            (fixture.ROOT_CONVERSATION_ID, fixture.SCOPE_ID),
        )
        fixture.populate(self.db)

    def retire_close_relations(self):
        # Test validate() independently of running 131 unrelated production migrations.
        self.db.commit()
        self.db.execute("PRAGMA foreign_keys=OFF")
        for name, in self.db.execute("SELECT name FROM sqlite_schema WHERE type='trigger'").fetchall():
            self.db.execute(f'DROP TRIGGER "{name}"')
        for name, in self.db.execute("SELECT name FROM sqlite_schema WHERE type='table' AND name GLOB 'close_*'").fetchall():
            self.db.execute(f'DROP TABLE "{name}"')
        self.db.execute("PRAGMA foreign_keys=ON")
        # Model postmigration missing-path reconciliation, not migration 196 cleanup.
        self.db.execute(
            "UPDATE work_scopes SET worktree_id=NULL, worktree_fingerprint=NULL WHERE id=?",
            (fixture.RESOURCE_SCOPE_ID,),
        )

    def test_pending_and_resource_cases_are_both_valid(self):
        fixture._validate_seed(self.db)
        self.assertEqual(self.db.execute("PRAGMA foreign_keys").fetchone(), (1,))
        self.assertEqual(self.db.execute("PRAGMA foreign_key_check").fetchall(), [])
        ordinals = self.db.execute("SELECT chronology_ordinal FROM close_obligations ORDER BY chronology_ordinal").fetchall()
        self.assertEqual(ordinals, [(-1,), (1,)])
        self.assertGreater(self.db.execute("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND name GLOB 'close_*'").fetchone()[0], 50)

    def test_expected_aggregate_and_negative_control(self):
        self.assertEqual(fixture._aggregate(self.db), (
            f"v1{len(fixture.RESOURCE_SCOPE_ID.encode())}:{fixture.RESOURCE_SCOPE_ID}1:g",
            f"v1{len(fixture.RESOURCE_SCOPE_ID.encode())}:{fixture.RESOURCE_SCOPE_ID}1:f",
        ))
        self.assertEqual(self.db.execute(
            "SELECT resource_kind, proof_kind, residual_reason, detail FROM close_retirement_resources ORDER BY resource_kind"
        ).fetchall(), [('browser_session', 'retired', None, None),
                       ('worktree', 'residual', 'removal_failed', 'fixture65 retained worktree')])

    def test_historical_seals_and_authority_remain_enforced(self):
        for sql in (
            "UPDATE close_attempt_scopes SET captured_worktree_identity='forged'",
            "UPDATE close_retirement_inspections SET fingerprint='forged'",
            "UPDATE close_expected_retirement_resources SET identity_value='forged'",
            "UPDATE close_obligations SET inspection_generation='forged' WHERE phase='needs_repair'",
        ):
            with self.subTest(sql=sql), self.assertRaises(sqlite3.IntegrityError):
                self.db.execute(sql)
        fixture._validate_seed(self.db)

    def test_prevalidation_detects_preserved_identity_drift(self):
        with patch.object(fixture, "WORKTREE_FINGERPRINT", "changed"):
            with self.assertRaisesRegex(RuntimeError, "scope/identities"):
                fixture._validate_seed(self.db)

    def test_postvalidation_requires_all_relations_absent(self):
        with self.assertRaisesRegex(RuntimeError, 'left Close tables'):
            fixture.validate(self.db)
        self.retire_close_relations()
        fixture.validate(self.db)
        self.db.execute("CREATE TABLE close_retirement_inspections (id TEXT)")
        with self.assertRaisesRegex(RuntimeError, 'left Close tables'):
            fixture.validate(self.db)

    def test_postvalidation_rejects_archived_resource_root(self):
        self.retire_close_relations()
        self.db.execute("UPDATE conversations SET archived=1 WHERE id=?", (fixture.RESOURCE_ROOT_ID,))
        with self.assertRaisesRegex(RuntimeError, 'preserved open'):
            fixture.validate(self.db)

    def test_postvalidation_rejects_pending_root_damage(self):
        self.retire_close_relations()
        self.db.execute("UPDATE conversations SET archived=1 WHERE id=?", (fixture.ROOT_CONVERSATION_ID,))
        with self.assertRaisesRegex(RuntimeError, 'pending fixture root'):
            fixture.validate(self.db)

    def test_postvalidation_rejects_fabricated_historical_continuity(self):
        self.retire_close_relations()
        self.db.execute(
            "UPDATE work_scopes SET worktree_id=?, worktree_fingerprint=? WHERE id=?",
            (fixture.WORKTREE_ID, fixture.WORKTREE_FINGERPRINT, fixture.RESOURCE_SCOPE_ID),
        )
        with self.assertRaisesRegex(RuntimeError, 'scope/identities'):
            fixture.validate(self.db)

    def test_postvalidation_rejects_lost_path_or_scope(self):
        self.retire_close_relations()
        for sql, args, error in (
            ("UPDATE work_scopes SET worktree_path='changed' WHERE id=?",
             (fixture.RESOURCE_SCOPE_ID,), 'scope/identities'),
            ("UPDATE conversations SET work_scope_id=? WHERE id=?",
             (fixture.SCOPE_ID, fixture.RESOURCE_ROOT_ID), 'preserved open'),
            ("UPDATE work_scopes SET lifecycle='retired' WHERE id=?",
             (fixture.RESOURCE_SCOPE_ID,), 'scope/identities'),
        ):
            with self.subTest(sql=sql):
                self.db.execute("SAVEPOINT damage")
                self.db.execute(sql, args)
                with self.assertRaisesRegex(RuntimeError, error):
                    fixture.validate(self.db)
                self.db.execute("ROLLBACK TO damage")
                self.db.execute("RELEASE damage")

    def test_no_false_log_or_post65_coverage_claim(self):
        self.assertIn('no tracing subscriber', fixture.REPORT['logging'])
        self.assertIn('postdate schema 65', fixture.REPORT['not_covered'])


if __name__ == "__main__":
    unittest.main()
