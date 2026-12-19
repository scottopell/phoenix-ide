    struct SseStressLlm {
        calls: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl phoenix_llm::LlmService for SseStressLlm {
        async fn complete(
            &self,
            request: &phoenix_llm::LlmRequest,
        ) -> Result<phoenix_llm::LlmResponse, phoenix_llm::LlmError> {
            let idx = self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let already_has_tool_result = request.messages.last().is_some_and(|m| {
                m.content
                    .iter()
                    .any(|b| matches!(b, phoenix_llm::ContentBlock::ToolResult { .. }))
            });
            phoenix_time::timer::sleep(std::time::Duration::from_millis(15)).await;
            if !already_has_tool_result && idx % 2 == 0 {
                return Ok(phoenix_llm::LlmResponse {
                    provider_replay: None,
                    content: vec![phoenix_llm::ContentBlock::tool_use(
                        format!("sse-tool-{idx}"),
                        "think",
                        serde_json::json!({"thoughts": format!("sse step {idx}")}),
                    )],
                    end_turn: false,
                    usage: phoenix_llm::Usage::default(),
                    usage_observation: phoenix_core::domain::llm_types::UsageObservation::default(),
                    stream_telemetry: phoenix_llm::ProviderStreamTelemetry::non_streaming(),
                });
            }
            Ok(phoenix_llm::LlmResponse {
                provider_replay: None,
                content: vec![phoenix_llm::ContentBlock::text(format!(
                    "sse-reply-{idx}-{}",
                    "x".repeat(256)
                ))],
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
    async fn patina_sse_server() {
        let db_path = std::env::var("PHOENIX_SSE_DB")
            .unwrap_or_else(|_| "/work/phoenix.db".to_string());
        let bind_addr = std::env::var("PHOENIX_SSE_BIND")
            .unwrap_or_else(|_| "0.0.0.0:8080".to_string());

        let db = Database::open(&db_path).await.expect("open sse db");
        crate::db::run_pending_migrations(db.pool())
            .await
            .expect("migrations");
        db.clear_direct_turn_retirements().await.expect("clear retirements");
        db.abandon_all_unactivated_sub_agent_batches(phoenix_time::utc_now())
            .await
            .expect("abandon batches");
        db.reset_all_to_idle().await.expect("reset_all_to_idle");

        if db.get_conversation("sse-conv").await.is_err() {
            db.create_conversation(
                "sse-conv",
                "sse-conv",
                "/tmp",
                true,
                None,
                Some("claude-sonnet-5-5"),
            )
            .await
            .expect("create sse-conv");
        }

        let llm = Arc::new(SseStressLlm {
            calls: std::sync::atomic::AtomicUsize::new(0),
        });
        let state = make_test_state_with_db_and_llm(db, llm);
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
        let listener = tokio::net::TcpListener::bind(&bind_addr)
            .await
            .expect("bind sse server");
        axum::serve(listener, app).await.expect("axum serve");
    }
