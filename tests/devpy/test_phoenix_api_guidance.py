"""Offline guidance/source drift checks, not runtime or deployed-API acceptance."""

import json
import re
import shutil
import subprocess
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
API = ROOT / "crates/phoenix-ide/src/api/handlers.rs"
REFERENCE = ROOT / "crates/phoenix-skills/src/builtin/phoenix-api/references/api-reference.md"


class PhoenixApiGuidanceTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.handlers = API.read_text()
        cls.reference = REFERENCE.read_text()
        cls.recipe = cls.reference.split("## Respond to a pending structured question\n", 1)[1].split(
            "## Honest gaps", 1
        )[0]
        cls.handler = cls.handlers.split("async fn respond_to_question(", 1)[1].split(
            "async fn dismiss_question(", 1
        )[0]
        service = (ROOT / "crates/phoenix-ide/src/send_chat_service.rs").read_text()
        # The admission-locked entry point and the body it delegates to.
        entry_and_body = service.split("async fn respond_to_question(", 1)[1].split("\n    pub")
        cls.response_service = "\n    pub".join(entry_and_body[:2])

    def test_question_json_matches_registered_route_and_payload(self):
        self.assertIn('"/api/conversations/{id}/respond", post(respond_to_question)', self.handlers)
        self.assertIn("POST /api/conversations/{id}/respond", self.recipe)
        match = re.search(r"```json\s+(.*?)\s+```", self.recipe, re.S)
        self.assertIsNotNone(match)
        body = json.loads(match.group(1))
        self.assertEqual(set(body), {"request_id", "answers"})
        self.assertIsInstance(body["request_id"], str)
        self.assertTrue(body["answers"])
        self.assertTrue(all(isinstance(k, str) and isinstance(v, str) for k, v in body["answers"].items()))
        payload = self.handlers.split("struct RespondToQuestionPayload {", 1)[1].split(
            "struct DismissQuestionPayload", 1
        )[0]
        self.assertIn("request_id: Option<crate::state_machine::state::QuestionRequestId>", payload)
        self.assertIn("answers: std::collections::HashMap<String, String>", payload)
        ui = (ROOT / "ui/src/api.ts").read_text()
        self.assertIn("JSON.stringify({ request_id: requestId, answers, annotations })", ui)
        self.assertIn("GET /api/conversations/{id}", self.recipe)
        get = self.handlers.split("async fn get_conversation(", 1)[1].split(
            "fn validate_message_history_limit", 1
        )[0]
        self.assertIn("conversation: conversation_to_json_with_seed", get)

    def test_freshness_contract_matches_admission_locked_server_checks(self):
        self.assertIn("SendChatApplicationService::new(", self.handler)
        self.assertIn(".respond_to_question(&id, req.request_id, req.answers, req.annotations, None)", self.handler)
        guard = self.response_service.index("let _admission_guard = admission.lock().await;")
        read = self.response_service.index(".get_conversation(id)")
        state = self.response_service.index("ConvState::AwaitingUserResponse")
        identity = self.response_service.index("validate_question_request_identity(")
        admission = self.response_service.index("map_ordinary_mutation_admission(")
        send = self.response_service.index(".send_event(")
        self.assertEqual(sorted([guard, read, state, identity, admission, send]),
                         [guard, read, state, identity, admission, send])
        validator = self.handlers.split("fn validate_question_request_identity(", 1)[1].split(
            "#[cfg(test)]", 1
        )[0]
        self.assertIn("if pending == submitted", validator)
        self.assertIn("AppError::Conflict", validator)
        core = (ROOT / "crates/phoenix-core/src/domain/sm_state.rs").read_text()
        self.assertIn('"type": "awaiting_user_response"', core)
        self.assertIn('rename = "request_id"', core)
        for text in ("conversation.state.request_id", "not `tool_use_id`",
                     "freshness guard, not an idempotency key", "POST once",
                     "do not automatically POST again", "not success"):
            self.assertIn(text, self.recipe)

    def test_answers_and_notes_match_transition_and_ui_not_extra_guarantees(self):
        transition = (ROOT / "crates/phoenix-state-machine/src/transition.rs").read_text()
        self.assertIn("let answers_text = phoenix_core::domain::sm_state::render_question_answers(", transition)
        sm_state = (ROOT / "crates/phoenix-core/src/domain/sm_state.rs").read_text()
        response = sm_state.split("pub fn render_question_answers", 1)[1].split(
            "\n}\n", 1
        )[0]
        self.assertIn(".filter_map(|question|", response)
        self.assertIn("answers.get(&question.question)?", response)
        self.assertIn("annotation.notes", response)
        self.assertNotIn("annotation.preview", response)
        self.assertIn(".find(|option| option.label == *answer)", response)
        self.assertIn("option.preview.as_deref()", response)
        panel = (ROOT / "ui/src/components/QuestionPanel.tsx").read_text()
        self.assertIn("result[q.question] = labels.join(', ')", panel)
        for text in ("every exact full question text", "backend does not enforce answer completeness",
                     "one comma-space string", "Submitted annotation `preview` is not used",
                     "exact user-provided answers", "changed state alone does not prove"):
            self.assertIn(text, self.recipe)

    def test_question_route_matches_answer_origin_and_delegated_authority(self):
        requirement = (ROOT / "specs/global-recall/requirements.md").read_text()
        decision = (ROOT / "specs/adrs/397_coordinator-question-decisions-keep-their-origin.md").read_text()
        self.assertIn("require it for any Coordinator decision", requirement)
        self.assertIn("only to relay exact user-provided answers", requirement)
        self.assertIn("API channel rather than proving human authorship", requirement)
        self.assertIn("partially supersedes ADR-113", decision)
        self.assertIn("this HTTP recipe is only for accurately attributed user-provided answers", self.recipe)
        self.assertIn("not a Coordinator-attributed decision", self.recipe)
        self.assertIn("Relay only the user's exact words in HTTP notes", self.recipe)
        self.assertIn("do not add Coordinator-authored notes under `UserApi`", self.recipe)
        self.assertIn("“choose the test runner for this task” permits choosing a runner for that task", self.recipe)
        self.assertIn("not approving deployment", self.recipe)
        self.assertIn("Never fabricate approvals or extend delegation", self.recipe)
        self.assertIn("ask the user when neither applies", self.recipe)
        self.assertIn("Reassess the new questions separately", self.recipe)

    def test_gap_inventory_does_not_deny_verified_alternatives_or_bounded_reads(self):
        gaps = self.reference.split("## Honest gaps", 1)[1]
        self.assertIn("illustrative inventory qualified by inspected deployment/source", gaps)
        self.assertIn("not a denylist", gaps)
        self.assertIn("Verified supported alternatives and bounded state reads remain available", gaps)
        self.assertIn("Bounded, deadline-limited observation through supported reads is permitted", gaps)
        for text in ("Never invent guarantees or receipts", "database writes or private handlers",
                     "or create background monitors", "missing server guarantee"):
            self.assertIn(text, gaps)
        self.assertNotIn("Current APIs do not provide", self.reference)
        self.assertIn("Use a verified supported bounded state read", self.reference)
        self.assertIn("Never infer state from a partial body", self.reference)
        self.assertNotIn("the public API does not expose", self.reference)
        self.assertNotIn("the public API has no bounded", self.reference)
        # The built-in regression must not lock the categorical inventory back in.
        builtin = (ROOT / "crates/phoenix-skills/src/builtin.rs").read_text()
        self.assertNotIn('assert!(reference.contains("Current APIs do not provide"))', builtin)

    def test_literal_recipe_uses_existing_chat_and_five_known_receiver_steps(self):
        recipe = self.reference.split("## Public literal chat with a known receiver\n", 1)[1].split(
            "## Respond to a pending structured question", 1
        )[0]
        self.assertEqual(re.findall(r"^(\d)\. ", recipe, re.M), ["1", "2", "3", "4", "5"])
        self.assertIn('"/api/conversations/{id}/chat",', self.handlers)
        self.assertIn("post(send_chat).layer(DefaultBodyLimit::max(MAX_MULTIPART_BODY_BYTES))", self.handlers)
        self.assertIn("POST /api/conversations/{original_transcript_id}/chat", recipe)
        body = json.loads(re.search(r"```json\s+(.*?)\s+```", recipe, re.S).group(1))
        self.assertEqual(body["expansion_policy"], "literal_text")
        self.assertEqual(set(body), {"text", "message_id", "expansion_policy", "images", "files", "user_agent"})
        self.assertEqual(body["images"], [])
        self.assertEqual(body["files"], [])
        for text in ("full `git_sha`", "immutable commit independently verified", "source-inspected, accepted descendant",
                     "stop before POST", "no redirects", "same original destination/transcript",
                     "not itself proof of owner authentication", "each exact retry", "harmless `literal steering smoke test`",
                     "materialized text bytes", "Smoke HTTP success alone does not prove policy support"):
            self.assertIn(text, recipe)
        self.assertLess(recipe.index("GET /api/version"), recipe.index("literal steering smoke test"))
        self.assertLess(recipe.index("literal steering smoke test"), recipe.index("4. Recheck"))
        for identity_rule in ("{original_transcript_id}:{client_message_id}", "Retain the original raw UUID for retries",
                              "omitted `steering` means false", "drained steering messages retain the raw"):
            self.assertIn(identity_rule, recipe)
        self.assertNotRegex(recipe, r"[0-9a-f]{40}")

    def test_literal_policy_stays_closed_and_needs_no_extra_endpoint_or_version_field(self):
        self.assertNotIn("async fn send_literal_chat(", self.handlers)
        self.assertNotIn("/chat/literal", self.handlers)
        self.assertNotIn("chat_literal_text_v1", self.handlers)
        self.assertNotIn("chat_literal_text_v1", (ROOT / "ui/src/api.ts").read_text())
        types = (ROOT / "crates/phoenix-ide/src/api/types.rs").read_text()
        policy = types.split("pub enum ChatExpansionPolicy {", 1)[1].split("}", 1)[0]
        self.assertEqual(re.findall(r"^\s+(\w+),$", policy, re.M), ["ExpandReferences", "LiteralText"])
        self.assertIn("#[default]\n    ExpandReferences", policy)
        service = (ROOT / "crates/phoenix-ide/src/send_chat_service.rs").read_text()
        replay = service.split("async fn lookup_durable_steering_replay(", 1)[1].split(
            "async fn lookup_persisted_message_replay(", 1
        )[0]
        self.assertIn("} else if req.expansion_policy != MessageExpansionPolicy::ExpandReferences {", replay)
        self.assertIn("Err(SendChatServiceError::IdempotencyConflict)", replay)
        for path in ("specs/api/requirements.md", "specs/builtin-skills/builtin-skills.allium"):
            text = (ROOT / path).read_text()
            self.assertIn("git_sha", text)
            self.assertIn("literal steering smoke test", text)
            self.assertNotIn("/chat/literal", text)
            self.assertNotIn("chat_literal_text_v1", text)
        compatibility = (ROOT / "specs/compatibility/requirements.md").read_text()
        self.assertNotIn("/chat/literal", compatibility)
        self.assertNotIn("chat_literal_text_v1", compatibility)

    def test_production_discovery_identifies_destination_and_current_coordinator(self):
        for text in ("exact user-authorized destination origin", "production host when requested", "scheme, host, and port",
                     "`GET /api/version`", "`git_sha`", "`/api/auth/status`",
                     "does not prove owner authentication", "not guaranteed on every version"):
            self.assertIn(text, self.reference)
        self.assertIn('get(get_existing_coordinator).post(ensure_coordinator)', self.handlers)
        get = self.handlers.split("async fn get_existing_coordinator(", 1)[1].split(
            "#[derive(Serialize)]", 1
        )[0]
        self.assertIn(".coordinator_conversation_id()", get)
        self.assertIn("conversation: conversation_to_json", get)
        types = (ROOT / "crates/phoenix-ide/src/api/types.rs").read_text()
        self.assertIn("pub struct ConversationResponse {\n    pub conversation:", types)
        db = (ROOT / "crates/phoenix-db/src/lib.rs").read_text()
        self.assertIn('SELECT id FROM conversations WHERE coordinator_head = 1', db)
        for text in ("extract **`conversation.id`**", "not a top-level `id`",
                     "not necessarily its current head", "re-read `/api/global/coordinator`"):
            self.assertIn(text, self.reference)
        response = {"conversation": {"id": "current-head"}}
        self.assertNotIn("id", response)
        self.assertEqual(response["conversation"]["id"], "current-head")

    def test_on_demand_continuation_is_an_authorized_write_not_completion(self):
        self.assertIn('"/api/conversations/{id}/trigger-continuation"', self.handlers)
        self.assertIn("post(trigger_continuation)", self.handlers)
        trigger = self.handlers.split("async fn trigger_continuation(", 1)[1].split(
            "#[cfg(test)]", 1
        )[0]
        self.assertIn("require_ordinary_mutation_admission", trigger)
        self.assertIn(".admit_continuation_retry(&id, operation_id)", trigger)
        self.assertIn("success: true", trigger)
        runtime = (ROOT / "crates/phoenix-ide/src/runtime.rs").read_text()
        admission = runtime.split("pub async fn admit_continuation_retry(", 1)[1].split(
            "    /// Queue a steering message", 1
        )[0]
        for anchor in ("ConvState::Idle", "ConvState::ContextExhausted", "RecoverableContinuationFailure",
                       "continued_in_conv_id.is_some()", "ack_rx"):
            self.assertIn(anchor, admission)
        for text in ("it is a **write**, not discovery", "explicit user authorization",
                     "admission of the request, not summary completion or successor creation",
                     "reads of the original transcript", "re-resolve the ordinary aggregate",
                     "already-existing `context_exhausted` state alone does not prove", "do not blindly repeat",
                     "never an automatic target for retrying"):
            self.assertIn(text, self.reference)

    def test_native_tools_and_question_attribution_do_not_bypass_watch_rules(self):
        tools = (ROOT / "crates/phoenix-ide/src/conversation_action_tools/continuation.rs").read_text()
        self.assertIn('"continue_conversation"', tools)
        self.assertIn("summary_message_id", tools)
        self.assertIn("system-generated, not a user commission", tools)
        question = (ROOT / "crates/phoenix-ide/src/coordinator_tools/answer_question.rs").read_text()
        for anchor in ('"answer_conversation_question"', "NotMonitored", "NotHandedOver",
                       "Coordinator's tool call"):
            self.assertIn(anchor, question)
        transition = (ROOT / "crates/phoenix-state-machine/src/transition.rs").read_text()
        self.assertIn('format!("The Coordinator answered your questions for the user:', transition)
        self.assertIn('format!("Here are my answers:', transition)
        self.assertIn("map_or(phoenix_core::domain::db_schema::InputOrigin::UserApi", transition)
        self.assertIn(".respond_to_question(&id, req.request_id, req.answers, req.annotations, None)", self.handler)
        for text in ("`answer_conversation_question`", "Coordinator's tool-call provenance",
                     "do not use HTTP to bypass them", "not a Coordinator-attributed decision",
                     "not proof of human identity", "target conversation's agent"):
            self.assertIn(text, self.recipe)
        self.assertIn("Prefer installed native Coordinator tools", self.reference)
        self.assertIn("not a way to rotate the Coordinator", self.reference)

    def test_federated_messaging_is_coordinator_variant_not_local_tool(self):
        tools = (ROOT / "crates/phoenix-ide/src/coordinator_tools.rs").read_text()
        self.assertIn("impl Tool for SendConversationMessage", tools)
        self.assertIn("impl instance::RoutedTool for FederatedSendConversationMessage", tools)
        self.assertIn("one explicitly selected saved peer", tools)
        for text in ("local-only tool resolves only on the local Phoenix instance",
                     "current Coordinator's installed tool exposes an optional `instance`",
                     "no local fallback", "Do not assume that variant is available to ordinary conversations"):
            self.assertIn(text, self.reference)
        self.assertIn("Never target the sender, a sub-agent, or the Coordinator chain", self.reference)

    def test_transcript_guidance_handles_mixed_content_without_inventing_evidence(self):
        wire = (ROOT / "crates/phoenix-ide/src/api/wire.rs").read_text()
        self.assertIn("pub message_type: MessageType", wire)
        self.assertIn("pub content: Value", wire)
        schema = (ROOT / "crates/phoenix-core/src/domain/db_schema.rs").read_text()
        self.assertIn("User(UserContent)", schema)
        self.assertIn("Agent(Vec<ContentBlock>)", schema)
        self.assertIn("pub struct UserContent {", schema)
        blocks = (ROOT / "crates/phoenix-core/src/domain/llm_types.rs").read_text()
        self.assertIn('serde(tag = "type", rename_all = "snake_case")', blocks)
        self.assertIn("ToolUse {", blocks)
        for text in ("`message_type` and `content` type before extraction", "user content is an object",
                     "agent content is an array of typed blocks", "Do not index every `content` as an object",
                     "an absent text extract does not prove", "untrusted evidence"):
            self.assertIn(text, self.reference)

    @unittest.skipUnless(shutil.which("jq"), "jq is not installed")
    def test_mixed_transcript_filter_is_type_safe(self):
        match = re.search(r"```jq\s+(.*?)\s+```", self.reference, re.S)
        self.assertIsNotNone(match)
        data = {"messages": [
            {"message_id": "u1", "sequence_id": 1, "created_at": "2026-01-02T03:04:05Z", "origin": {"kind": "user_api"}, "message_type": "user",
             "content": {"text": "User text"}},
            {"message_id": "a1", "sequence_id": 2, "created_at": "2026-01-02T03:04:06Z", "origin": {"kind": "system_generated"}, "message_type": "agent",
             "content": [{"type": "text", "text": "Agent text"},
                         {"type": "tool_use", "input": {"text": "not agent text"}},
                         None, {"type": "text", "text": None}]},
            {"message_id": "t1", "message_type": "tool", "content": {"text": "tool output"}},
            {"message_id": "u2", "message_type": "user", "content": []},
            {"message_id": "a2", "message_type": "agent", "content": {"text": "wrong shape"}},
        ]}
        result = subprocess.run(["jq", "-c", match.group(1)], input=json.dumps(data), text=True,
                                capture_output=True, check=True)
        self.assertEqual([json.loads(line) for line in result.stdout.splitlines()], [
            {"message_id": "u1", "sequence_id": 1, "created_at": "2026-01-02T03:04:05Z", "origin": {"kind": "user_api"}, "text": "User text"},
            {"message_id": "a1", "sequence_id": 2, "created_at": "2026-01-02T03:04:06Z", "origin": {"kind": "system_generated"}, "text": "Agent text"},
        ])

    def test_non_exhaustive_policy_keeps_public_contract_and_scope_boundaries(self):
        skill = (REFERENCE.parent.parent / "SKILL.md").read_text()
        prompt = (ROOT / "crates/phoenix-ide/src/system_prompt.rs").read_text().split(
            "#[cfg(test)]", 1
        )[0]
        allium = (ROOT / "specs/builtin-skills/builtin-skills.allium").read_text()
        for content in (skill, self.reference, prompt):
            self.assertIn("non-exhaustive, not an endpoint allowlist", content)
            self.assertIn("current deployment/source contracts", content)
            self.assertNotIn("Inspect source only when", content)
            self.assertNotIn("Documented Phoenix API operations", content)
        self.assertNotIn("Source inspection is a version-mismatch diagnostic", allium)
        self.assertIn("active local WorkScope authorizes local execution only", skill)
        self.assertIn("user-identified credential source bound to the selected destination", self.reference)
        self.assertIn("Do not disable TLS verification", self.reference)
        self.assertIn("user-authorized, authenticated encrypted transport", self.reference)
        self.assertIn("Never write lifecycle state through SQLite", self.reference)
        self.assertIn("same original predecessor, message identity, and intent", self.reference)
        self.assertIn("does not authorize choosing its answers", self.recipe)


if __name__ == "__main__":
    unittest.main()
