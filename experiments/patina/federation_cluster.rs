use super::*;
use crate::api::federation::subscriptions::{
    SubscriptionV2Operation, SubscriptionV2Request, SubscriptionV2Response, SubscriptionV2Result,
};
use crate::api::federation::{
    RemoteMessageText, RemoteQueryDatabaseRequest, RemoteSendMessageRequest, RemoteSendTarget,
    RemoteSenderAttestation,
};
use crate::api::handlers::hard_delete_cascade_tests::make_test_state_with_db_and_llm;
use phoenix_core::domain::federation_subscription::{
    SubscriptionCursor, SubscriptionEventReplay, SubscriptionReference,
};
use phoenix_core::domain::instance_identity::{
    FederationCredentialVerifier, InstanceId, PeerBearerCredential,
};
use phoenix_core::domain::product_conversation::ProductConversationId;
use std::str::FromStr as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use uuid::Uuid;

const PEER_A_ID_STR: &str = "11111111-1111-4111-8111-111111111111";
const PEER_B_ID_STR: &str = "22222222-2222-4222-8222-222222222222";
const FED_TOKEN: &str = "phx_peer_11111111111111111111111111111111aaaaaaaaaaa";
const TARGET_CONV_ID: &str = "fed-target";

struct FedStressLlm {
    calls: AtomicUsize,
}

#[async_trait::async_trait]
impl phoenix_llm::LlmService for FedStressLlm {
    async fn complete(
        &self,
        request: &phoenix_llm::LlmRequest,
    ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
        let idx = self.calls.fetch_add(1, Ordering::SeqCst);
        let already_has_tool_result = request.messages.last().is_some_and(|m| {
            m.content
                .iter()
                .any(|b| matches!(b, phoenix_llm::ContentBlock::ToolResult { .. }))
        });
        phoenix_time::timer::sleep(Duration::from_millis(15)).await;
        if !already_has_tool_result && idx % 2 == 0 {
            return Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: vec![phoenix_llm::ContentBlock::tool_use(
                    format!("fed-tool-{idx}"),
                    "think",
                    serde_json::json!({"thoughts": format!("fed step {idx}")}),
                )],
                end_turn: false,
                usage: phoenix_llm::Usage::default(),
                usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
            });
        }
        Ok(phoenix_llm::LlmResponse {
            provider_replay: None,
            content: vec![phoenix_llm::ContentBlock::text(format!("fed-reply-{idx}"))],
            end_turn: true,
            usage: phoenix_llm::Usage::default(),
            usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
            stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
        })
    }

    #[allow(clippy::unnecessary_literal_bound)]
    fn model_id(&self) -> &str {
        "claude-sonnet-5-5"
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn patina_fed_peer_b() {
    let db_path =
        std::env::var("PHOENIX_FED_DB").unwrap_or_else(|_| "/work/phoenix.db".to_string());
    let bind_addr =
        std::env::var("PHOENIX_FED_BIND").unwrap_or_else(|_| "0.0.0.0:8443".to_string());

    let db = crate::db::Database::open(&db_path)
        .await
        .expect("open peer_b db");
    crate::db::run_pending_migrations(db.pool())
        .await
        .expect("migrations");
    db.clear_direct_turn_retirements().await.unwrap();
    db.abandon_all_unactivated_sub_agent_batches(phoenix_time::utc_now())
        .await
        .unwrap();
    db.reset_all_to_idle().await.unwrap();

    // Pin deterministic receiver instance_id so caller knows destination across reboots
    sqlx::query("UPDATE instance_identity SET instance_id = ?1 WHERE singleton_key = 1")
        .bind(PEER_B_ID_STR)
        .execute(db.pool())
        .await
        .expect("pin peer_b instance_id");

    // Pre-enroll peer_a idempotently on first boot so existing subscriptions survive peer-b reboots
    let existing_enrollment: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM federation_enrollments WHERE caller_instance_id = ?1",
    )
    .bind(PEER_A_ID_STR)
    .fetch_one(db.pool())
    .await
    .unwrap_or(0);
    if existing_enrollment == 0 {
        let peer_a_id = InstanceId::from_str(PEER_A_ID_STR).unwrap();
        let credential = PeerBearerCredential::parse(FED_TOKEN.to_string()).unwrap();
        let verifier = FederationCredentialVerifier::from_bearer(credential.expose().as_bytes());
        db.replace_federation_enrollment(peer_a_id, &"patina peer_a".parse().unwrap(), &verifier)
            .await
            .expect("enroll peer_a");
    }

    // Ensure target conversation exists
    if db.get_conversation(TARGET_CONV_ID).await.is_err() {
        db.create_conversation(
            TARGET_CONV_ID,
            TARGET_CONV_ID,
            "/tmp",
            true,
            None,
            Some("claude-sonnet-5-5"),
        )
        .await
        .expect("create fed-target");
    }

    let llm = Arc::new(FedStressLlm {
        calls: AtomicUsize::new(0),
    });
    let mut state = make_test_state_with_db_and_llm(db, llm);
    crate::api::federation::gate::enable_test_federation(&mut state);
    state
        .runtime
        .start_direct_turn_worker()
        .await
        .expect("start_direct_turn_worker");
    state
        .runtime
        .settle_persisted_llm_requests()
        .await
        .expect("settle_persisted_llm_requests");

    let app = create_router(state);
    let listener = TcpListener::bind(&bind_addr)
        .await
        .expect("bind peer-b HTTP listener");
    axum::serve(listener, app).await.expect("axum serve peer-b");
}

async fn post_json(
    host_port: &str,
    path: &str,
    body: &impl serde::Serialize,
) -> Result<(u16, String), String> {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let payload = serde_json::to_string(body).map_err(|e| format!("ser: {e}"))?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nAuthorization: Bearer {FED_TOKEN}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let mut stream = phoenix_time::timer::timeout(
        Duration::from_secs(6),
        tokio::net::TcpStream::connect(host_port),
    )
    .await
    .map_err(|_| "connect timeout".to_string())?
    .map_err(|e| format!("connect: {e}"))?;
    phoenix_time::timer::timeout(Duration::from_secs(6), stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "write timeout".to_string())?
        .map_err(|e| format!("write: {e}"))?;
    let mut raw = Vec::new();
    phoenix_time::timer::timeout(Duration::from_secs(10), stream.read_to_end(&mut raw))
        .await
        .map_err(|_| "read timeout".to_string())?
        .map_err(|e| format!("read: {e}"))?;
    let text = String::from_utf8(raw).map_err(|e| format!("utf8: {e}"))?;
    let (head, resp_body) = text
        .split_once("\r\n\r\n")
        .ok_or_else(|| format!("malformed http response: {}", &text[..text.len().min(80)]))?;
    let status: u16 = head
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("missing status in {head}"))?;
    let decoded = if head
        .to_ascii_lowercase()
        .contains("transfer-encoding: chunked")
    {
        let mut out = String::new();
        let mut rest = resp_body;
        loop {
            let Some((hex_len, after_len)) = rest.split_once("\r\n") else {
                break;
            };
            let n = usize::from_str_radix(hex_len.trim(), 16).unwrap_or(0);
            if n == 0 {
                break;
            }
            if after_len.len() < n {
                return Err("truncated chunked body".into());
            }
            out.push_str(&after_len[..n]);
            rest = after_len[n..]
                .strip_prefix("\r\n")
                .unwrap_or(&after_len[n..]);
        }
        out
    } else {
        resp_body.to_string()
    };
    Ok((status, decoded))
}

async fn query_peer_b(
    host_port: &str,
    peer_b_id: InstanceId,
    sql: &str,
) -> Result<Vec<Vec<serde_json::Value>>, String> {
    let req = RemoteQueryDatabaseRequest {
        destination_instance_id: peer_b_id,
        sql: sql.to_string(),
    };
    let (status, body) = post_json(host_port, "/api/federation/peer/query-database", &req).await?;
    if !(200..300).contains(&status) {
        return Err(format!("http {status}: {body}"));
    }
    let val: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("json: {e}"))?;
    let rows = val["result"]["rows"]
        .as_array()
        .ok_or_else(|| format!("missing result.rows in {val}"))?
        .iter()
        .map(|r| r.as_array().cloned().unwrap_or_default())
        .collect();
    Ok(rows)
}

fn cell_str(cell: &serde_json::Value) -> Option<&str> {
    cell.as_str()
        .or_else(|| cell.get("value").and_then(|v| v.as_str()))
}

fn cell_i64(cell: &serde_json::Value) -> Option<i64> {
    cell.as_i64()
        .or_else(|| cell.get("value").and_then(|v| v.as_i64()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run via experiments/patina"]
async fn patina_fed_peer_a() {
    let host_port =
        std::env::var("PHOENIX_FED_PEER_B_ADDR").unwrap_or_else(|_| "peer-b:8443".to_string());
    let do_settle = std::env::var("PHOENIX_FED_SETTLE").unwrap_or_else(|_| "1".into()) == "1";

    let peer_a_id = InstanceId::from_str(PEER_A_ID_STR).unwrap();
    let peer_b_id = InstanceId::from_str(PEER_B_ID_STR).unwrap();

    // 1. Discover fed-target's product_conversation_id via federated query-database
    let prod_id: ProductConversationId =
        phoenix_time::timer::timeout(Duration::from_secs(120), async {
            loop {
                if let Ok(rows) = query_peer_b(
                    &host_port,
                    peer_b_id,
                    "SELECT product_conversation_id FROM conversations WHERE id = 'fed-target'",
                )
                .await
                {
                    if let Some(row) = rows.first() {
                        if let Some(s) = row.first().and_then(cell_str) {
                            return ProductConversationId::parse(s.to_string()).unwrap();
                        }
                    }
                }
                phoenix_time::timer::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("could not discover fed-target product_conversation_id");

    // 2. Create federated subscription v2 on peer-b (retrying across transient faults)
    let sub_id = Uuid::from_u128(0xaaaa_bbbb_cccc_4ddd_8eee_000000000001);
    let sub_ref = SubscriptionReference {
        instance_id: peer_b_id,
        product_conversation_id: prod_id.clone(),
    };
    let create_req = SubscriptionV2Request {
        caller_instance_id: peer_a_id,
        reference: sub_ref.clone(),
        subscription_id: sub_id,
        operation: SubscriptionV2Operation::Create,
    };
    phoenix_time::timer::timeout(Duration::from_secs(120), async {
        loop {
            if let Ok((status, body)) = post_json(
                &host_port,
                "/api/federation/peer/subscriptions/v2/create",
                &create_req,
            )
            .await
            {
                if (200..300).contains(&status) {
                    let parsed: SubscriptionV2Response = serde_json::from_str(&body).unwrap();
                    assert_eq!(parsed.reference, sub_ref);
                    return;
                }
            }
            phoenix_time::timer::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("federated subscription create failed");

    // 3. Send 6 distinct federated messages (with deliberate duplicate replays + retries across faults)
    let mut max_seq_seen = SubscriptionCursor::START;
    let mut observed_facts = 0usize;
    let mut markers = Vec::new();
    for i in 1..=6u128 {
        let op_id = Uuid::from_u128(0xfed0_0000_0000_4000_8000_0000_0000_0000 + i);
        let marker = format!("FED_MARKER_{i:02}");
        markers.push(marker.clone());
        let send_req = RemoteSendMessageRequest {
            destination_instance_id: peer_b_id,
            target: RemoteSendTarget::ProductConversation {
                product_conversation_id: prod_id.clone(),
            },
            message_id: op_id,
            message: RemoteMessageText::parse(format!("federated payload {marker}")).unwrap(),
            sender: RemoteSenderAttestation::RemoteApi {},
        };

        phoenix_time::timer::timeout(Duration::from_secs(180), async {
            loop {
                if let Ok((status, _)) = post_json(
                    &host_port,
                    "/api/federation/peer/send-conversation-message",
                    &send_req,
                )
                .await
                {
                    if (200..300).contains(&status) {
                        return;
                    }
                }
                phoenix_time::timer::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("federated send {marker} timed out"));

        // Deliberate idempotent replay of the exact same op_id (must NOT duplicate!)
        let _ = post_json(
            &host_port,
            "/api/federation/peer/send-conversation-message",
            &send_req,
        )
        .await;

        // Poll subscription v2 replay mid-flight from START, verifying strict event ordering
        let replay_req = SubscriptionV2Request {
            caller_instance_id: peer_a_id,
            reference: sub_ref.clone(),
            subscription_id: sub_id,
            operation: SubscriptionV2Operation::Replay {
                after: SubscriptionCursor::START,
            },
        };
        if let Ok((status, body)) = post_json(
            &host_port,
            "/api/federation/peer/subscriptions/v2/replay",
            &replay_req,
        )
        .await
        {
            if (200..300).contains(&status) {
                if let Ok(parsed) = serde_json::from_str::<SubscriptionV2Response>(&body) {
                    if let SubscriptionV2Result::Replay {
                        replay: SubscriptionEventReplay::Facts { events },
                    } = parsed.result
                    {
                        let mut prev = SubscriptionCursor::START;
                        for ev in &events {
                            assert!(ev.sequence > prev, "non-monotonic replay sequence");
                            prev = ev.sequence;
                        }
                        assert!(
                            prev >= max_seq_seen,
                            "subscription replay cursor regressed across polls: {max_seq_seen:?} -> {prev:?}"
                        );
                        max_seq_seen = prev;
                        observed_facts = events.len();
                    }
                }
            }
        }
    }

    // 4. End injected faults and wait for peer-b recovery
    if do_settle {
        let out = std::process::Command::new("patina")
            .args(["ctl", "settle", "40"])
            .output()
            .expect("spawn patina ctl settle");
        assert!(
            out.status.success(),
            "patina ctl settle failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    // 5. Wait for peer-b's fed-target to finish all queued turns & reach idle
    phoenix_time::timer::timeout(Duration::from_secs(45), async {
        loop {
            if let Ok(rows) = query_peer_b(
                &host_port,
                peer_b_id,
                "SELECT state, (SELECT COUNT(*) FROM steering_messages WHERE conversation_id = 'fed-target') FROM conversations WHERE id = 'fed-target'",
            )
            .await
            {
                if let Some(row) = rows.first() {
                    let st = row.first().and_then(cell_str).unwrap_or("");
                    let q = row.get(1).and_then(cell_i64).unwrap_or(-1);
                    if st.contains("\"idle\"") && q == 0 {
                        return;
                    }
                }
            }
            phoenix_time::timer::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("peer-b fed-target never reached idle with empty steering queue after settle");

    // 6. Authoritative verification on peer-b via federated query-database
    let rows_res = query_peer_b(
        &host_port,
        peer_b_id,
        "SELECT sequence_id, message_id, message_type, content FROM messages WHERE conversation_id = 'fed-target' ORDER BY sequence_id ASC",
    )
    .await
    .expect("final query_peer_b failed");

    let mut prev_seq = 0i64;
    let mut seen_ids = std::collections::HashSet::new();
    let mut contents = Vec::new();
    for row in &rows_res {
        let seq =
            cell_i64(&row[0]).unwrap_or_else(|| panic!("expected integer seq, got {:?}", row[0]));
        let mid = cell_str(&row[1])
            .unwrap_or_else(|| panic!("expected text mid, got {:?}", row[1]))
            .to_string();
        let content = cell_str(&row[3])
            .unwrap_or_else(|| panic!("expected text content, got {:?}", row[3]))
            .to_string();
        assert!(
            seq > prev_seq,
            "non-monotonic sequence_id on peer-b: {prev_seq} -> {seq}"
        );
        prev_seq = seq;
        assert!(
            seen_ids.insert(mid.clone()),
            "duplicate message_id {mid} on peer-b"
        );
        contents.push(content);
    }

    for marker in &markers {
        let count = contents.iter().filter(|c| c.contains(marker)).count();
        assert_eq!(
            count,
            1,
            "FEDERATION INTEGRITY FAILURE for {marker}: expected count=1, got {count} (total msgs={})",
            contents.len()
        );
    }

    // Final subscription v2 replay must succeed and hold/advance cursor monotonically
    let final_replay = SubscriptionV2Request {
        caller_instance_id: peer_a_id,
        reference: sub_ref,
        subscription_id: sub_id,
        operation: SubscriptionV2Operation::Replay {
            after: SubscriptionCursor::START,
        },
    };
    let (status, body) = post_json(
        &host_port,
        "/api/federation/peer/subscriptions/v2/replay",
        &final_replay,
    )
    .await
    .expect("final subscription replay transport");
    assert!(
        (200..300).contains(&status),
        "final replay http {status}: {body}"
    );
    let final_resp: SubscriptionV2Response =
        serde_json::from_str(&body).expect("final subscription replay json");
    if let SubscriptionV2Result::Replay {
        replay: SubscriptionEventReplay::Facts { events },
    } = final_resp.result
    {
        let mut prev = SubscriptionCursor::START;
        for ev in &events {
            assert!(ev.sequence > prev, "non-monotonic final replay sequence");
            prev = ev.sequence;
        }
        assert!(
            prev >= max_seq_seen,
            "final subscription replay regressed: {max_seq_seen:?} -> {prev:?}"
        );
        max_seq_seen = prev;
        observed_facts = events.len();
    }

    println!(
        "FED_CLUSTER_OK total_msgs={} markers=6 sub_facts={} cursor={:?}",
        contents.len(),
        observed_facts,
        max_seq_seen
    );
}
