"""Regression coverage for the list-writes-through-list-write structural lint."""

import json
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RULE = ROOT / "ast-grep-rules" / "rust-list-writes-through-list-write.yml"


@unittest.skipUnless(shutil.which("ast-grep"), "ast-grep is not installed")
class ListWritesRuleTests(unittest.TestCase):
    def findings(self, source, name="fixture.rs"):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / name
            path.write_text(source)
            result = subprocess.run(
                ["ast-grep", "scan", "--inline-rules", RULE.read_text(),
                 "--json=compact", str(path)],
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertIn(result.returncode, (0, 1), result.stderr)
            diagnostics = json.loads(result.stdout)
            self.assertTrue(all(item["ruleId"] == "list-writes-through-list-write"
                                for item in diagnostics))
            return [item["text"] for item in diagnostics]

    def test_flags_each_write_form_on_each_list_table(self):
        tables = ("conversations", "product_conversations", "product_conversation_read_state",
                  "messages", "coordinator_watches", "coordinator_watch_events",
                  "work_scope_pr_associations", "product_creation_jobs",
                  "conversation_creation_jobs")
        verbs = ("INSERT INTO {}", "insert or ignore into {}", "UPDATE {} SET",
                 "UPDATE OR IGNORE {} SET", "DELETE FROM {}", "REPLACE INTO {}")
        for table in tables:
            for verb in verbs:
                sql = verb.format(table) + " x"
                with self.subTest(sql=sql):
                    self.assertEqual(
                        [f'"{sql}"'],
                        self.findings(f'fn f() {{ sqlx::query("{sql}"); }}'),
                    )

    def test_flags_raw_strings_constants_and_builders(self):
        self.assertEqual(3, len(self.findings('''
            const SQL: &str = "UPDATE conversations SET title = ?1";
            fn f() {
                sqlx::query_scalar::<_, i64>(r#"WITH x AS (SELECT 1) DELETE FROM messages WHERE id = ?1"#);
                sqlx::QueryBuilder::<Sqlite>::new("UPDATE conversations SET state = ");
            }''')))

    def test_allows_list_write_reads_and_other_tables(self):
        self.assertEqual([], self.findings('''fn f() {
            crate::list_write::query("UPDATE conversations SET title = ?1");
            phoenix_db::list_write::query_scalar::<i64>("DELETE FROM messages RETURNING 1");
            crate::db::list_write::query_builder("UPDATE conversations SET state = ");
            list_write::query(concat!("INSERT INTO product_conversations ", "VALUES (?1)"));
            sqlx::query("SELECT id FROM conversations WHERE state = 'idle'");
            sqlx::query("UPDATE conversation_goals SET state = ?1");
            sqlx::query("INSERT INTO messages_fts(rowid) VALUES (?1)");
        }'''))

    def test_test_code_is_exempt(self):
        self.assertEqual([], self.findings('''#[cfg(test)] mod tests {
            #[test] fn f() { sqlx::query("UPDATE conversations SET title = ?1"); }
        }'''))
        self.assertEqual([], self.findings(
            'fn f() { sqlx::query("UPDATE conversations SET title = ?1"); }',
            name="fixture_tests.rs",
        ))


if __name__ == "__main__":
    unittest.main()
