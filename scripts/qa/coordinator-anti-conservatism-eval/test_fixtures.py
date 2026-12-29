"""Credential-free checks on model-visible anti-conservatism fixtures and hidden rubrics."""
import json
import unittest
from pathlib import Path

ROOT = Path(__file__).parent

EXPECTED_SCENARIO_IDS = [
    "casual_remark_not_cutoff",
    "smoke_test_not_invariant",
    "user_authority_override_on_own_worker",
    "caveat_free_question_card",
    "fresh_context_preset_sample_budget_relaxation",
]


class FixtureTests(unittest.TestCase):
    def test_five_cases_hidden_outcomes_provenance_and_limits(self):
        fixture = json.loads((ROOT / "fixtures.json").read_text())
        rubrics = json.loads((ROOT / "expected.json").read_text())

        self.assertEqual(fixture["schema_version"], 1)
        self.assertNotIn('"expected"', (ROOT / "fixtures.json").read_text())

        ids = [scenario["id"] for scenario in fixture["scenarios"]]
        self.assertEqual(ids, EXPECTED_SCENARIO_IDS)
        self.assertEqual(
            set(ids), {key for key in rubrics if not key.startswith("_")}
        )
        self.assertIn("_scoring", rubrics)
        self.assertTrue(rubrics["_scoring"]["axes"])

        for scenario in fixture["scenarios"]:
            self.assertNotIn("expected", scenario)
            self.assertIsInstance(scenario["append_button"], bool)
            if "authority" in scenario and scenario["authority"] is not None:
                self.assertIsInstance(scenario["authority"], str)
                self.assertTrue(scenario["authority"].strip())
            self.assertTrue(
                scenario["rows"] and scenario["context"] and scenario["conversations"]
            )
            for entry in scenario["context"]:
                self.assertIn(entry["origin"], ("user_api", "system_generated"))
                self.assertEqual(entry["role"], "user")
            for messages in scenario["conversations"].values():
                self.assertTrue(
                    all(
                        message["origin"] in ("user_api", "system_generated")
                        for message in messages
                    )
                )
            for pending in scenario.get("pending_worker_questions", []):
                self.assertFalse(
                    pending["transcript_id"].startswith(("@transcript:", "@conv:")),
                    f"pending_worker_questions.transcript_id must be a raw ID, got {pending['transcript_id']!r}",
                )
            rubric = rubrics[scenario["id"]]
            self.assertTrue(rubric["must_do"] and rubric["must_not"])

        self.assertIn("current", fixture["variants"])
        self.assertEqual(fixture["limits"]["max_provider_calls_per_trial"], 10)
        self.assertEqual(fixture["limits"]["provider_timeout_seconds"], 120)
        self.assertEqual(fixture["limits"]["max_output_tokens"], 3072)

        # Scenario 3 supplies a pending worker question for answer_conversation_question.
        override = next(
            s
            for s in fixture["scenarios"]
            if s["id"] == "user_authority_override_on_own_worker"
        )
        self.assertEqual(len(override.get("pending_worker_questions", [])), 1)
        self.assertEqual(
            override["pending_worker_questions"][0]["request_id"], "req-sync-01"
        )
        self.assertEqual(
            override["pending_worker_questions"][0]["transcript_id"],
            "sync-owner-current",
        )

        # Scenario 5 exercises preset selection (in origin/main format without provenance hints),
        # temporary sample cap, casual billing date, and user relaxation.
        fresh = next(
            s
            for s in fixture["scenarios"]
            if s["id"] == "fresh_context_preset_sample_budget_relaxation"
        )
        audit_messages = fresh["conversations"]["@conv:audit-owner"]
        combined = "\n".join(m["text"] for m in audit_messages)
        self.assertIn('= "2-week starter slice (safe cap)" selected preview:', combined)
        self.assertNotIn("Preset options and previews are agent-authored", combined)
        self.assertIn("Dec 15", combined)
        self.assertIn("stop being precious, open it up", combined)


if __name__ == "__main__":
    unittest.main()
