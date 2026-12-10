//! Explicit opt-in qualification of Gemini tool rounds against the configured gateway.

use phoenix_core::domain::{
    llm_types::{
        ContentBlock, EffectiveEffort, EffectiveServiceTier, LlmMessage, LlmRequest, MessageRole,
        ModelEffort, PromptCacheKey, SystemContent, ToolDefinition,
    },
    provider_replay::ProviderReplayUpdate,
    tool_availability::ToolAvailability,
};
use phoenix_llm::{LlmConfig, ModelRegistry};

const GEMINI_MODELS: [&str; 5] = [
    "google/gemini-4-neon",
    "google/gemini-4-hydrogen",
    "google/gemini-4-carbon",
    "google/gemini-4-argon",
    "google/gemini-3.8-flash",
];

/// A credential helper resolves in the background; until it finishes, calls
/// fail with `recovery_in_progress` and must be retried.
async fn retry_while_authenticating<F, Fut>(
    mut call: F,
) -> Result<phoenix_core::domain::llm_types::LlmResponse, phoenix_llm::LlmError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<
        Output = Result<phoenix_core::domain::llm_types::LlmResponse, phoenix_llm::LlmError>,
    >,
{
    for _ in 0..120 {
        match call().await {
            Err(error) if error.recovery_in_progress => {
                // test-timing-allow: the live credential helper exposes no completion signal; poll it
                phoenix_time::timer::sleep(std::time::Duration::from_millis(500)).await;
            }
            other => return other,
        }
    }
    call().await
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
#[ignore = "uses configured gateway credentials and incurs small inference charges"]
async fn gemini_gateway_signed_tool_rounds() {
    let config = LlmConfig::from_env(std::sync::Arc::new(
        phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect(),
    ));
    assert!(config.openai_chat_completions_base_url.is_some());
    let registry = ModelRegistry::new(&config);
    for model in GEMINI_MODELS {
        let client = registry
            .get(model)
            .expect("Gemini gateway model registered");
        for streaming in [false, true] {
            let mut request = LlmRequest {
                system: vec![SystemContent::new("Use report_number to report the user's number. After receiving the result, reply with exactly OK.")],
                messages: vec![LlmMessage { source_message_id: None, role: MessageRole::User, content: vec![ContentBlock::text("Report number 7 with the tool.")] }],
                provider_replay: None,
                output_replay: vec![],
                tool_availability: ToolAvailability::all(vec![ToolDefinition { defer_loading: false, name: "report_number".into(), description: "Report the requested number.".into(), input_schema: serde_json::json!({"type":"object","properties":{"number":{"type":"integer"}},"required":["number"],"additionalProperties":false}) }]),
                max_tokens: 2048,
                effective_effort: EffectiveEffort::explicit(ModelEffort::Low),
                service_tier: EffectiveServiceTier::Standard,
                telemetry: None,
                cache_key: PromptCacheKey::ephemeral(),
            };
            let (tx, mut rx) = tokio::sync::mpsc::channel(128);
            let drain = tokio::spawn(async move {
                while phoenix_time::timer::timeout(std::time::Duration::from_secs(660), rx.recv())
                    .await
                    .expect("live gateway stream closes within its request deadline")
                    .is_some()
                {}
            });
            let response = if streaming {
                retry_while_authenticating(|| client.complete_streaming(&request, &tx)).await
            } else {
                retry_while_authenticating(|| client.complete(&request)).await
            }
            .expect("first gateway tool call succeeds");
            assert!(!response.end_turn);
            if let Some(reasoning) = response.usage.reasoning_tokens {
                assert!(response.usage.output_tokens >= reasoning);
            }
            let call_id = response
                .content
                .iter()
                .find_map(|block| {
                    if let ContentBlock::ToolUse { id, name, input } = block {
                        assert_eq!(name, "report_number");
                        assert_eq!(input, &serde_json::json!({"number":7}));
                        Some(id.clone())
                    } else {
                        None
                    }
                })
                .expect("provider issued report_number");
            let Some(ProviderReplayUpdate::ChatCompletions(set)) = response.provider_replay else {
                panic!("provider signature retained privately")
            };
            assert!(!set.tool_signatures.is_empty());
            let set = set.with_owner_message_id("assistant-tool".into());
            // A fresh deserialized replay value exercises the restart representation.
            let restored = serde_json::from_str::<
                phoenix_core::domain::responses_replay::ChatResponseSet,
            >(&serde_json::to_string(&set).unwrap())
            .unwrap();
            request.output_replay.push(restored.into());
            request.messages.push(LlmMessage {
                source_message_id: Some("assistant-tool".into()),
                role: MessageRole::Assistant,
                content: response.content,
            });
            request.messages.push(LlmMessage {
                source_message_id: None,
                role: MessageRole::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: call_id,
                    content: "{\"reported\":7}".into(),
                    is_error: false,
                    images: vec![],
                }],
            });
            let answer = if streaming {
                client.complete_streaming(&request, &tx).await
            } else {
                client.complete(&request).await
            }
            .expect("signed gateway tool continuation succeeds");
            assert!(answer.end_turn);
            assert!(answer
                .content
                .iter()
                .any(|block| matches!(block,ContentBlock::Text { text } if text.trim() == "OK")));
            request.messages.push(LlmMessage {
                source_message_id: Some("assistant-final".into()),
                role: MessageRole::Assistant,
                content: answer.content,
            });
            request.output_replay.clear();
            request.messages.push(LlmMessage {
                source_message_id: None,
                role: MessageRole::User,
                content: vec![ContentBlock::text(
                    "New turn: reply with exactly DONE. No tool is needed.",
                )],
            });
            let settled = if streaming {
                client.complete_streaming(&request, &tx).await
            } else {
                client.complete(&request).await
            }
            .expect("settled tool history remains usable after private replay retires");
            assert!(settled.end_turn);
            println!("{model}: streaming={streaming} signed tool round passed");
            drop(tx);
            drain.await.unwrap();
        }
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
#[ignore = "uses configured gateway credentials and incurs small inference charges"]
async fn gemini_gateway_tool_result_images() {
    use phoenix_core::domain::llm_types::ImageSource;

    let config = LlmConfig::from_env(std::sync::Arc::new(
        phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect(),
    ));
    let registry = ModelRegistry::new(&config);
    // Generated 64x64 solid magenta PNG, containing no private or repository data.
    let image = ImageSource::Base64 {
        media_type: "image/png".into(),
        data: "iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAIAAAAlC+aJAAAAdklEQVR4nO3PQQkAMAzAwPo33Yno4xgEIuAyO/t1wwUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWNKAFDWhBA1rQgBY0oAUNaEEDWtCAFjSgBQ1oQQNa0IAWHHtBp+HSthEAJgAAAABJRU5ErkJggg==".into(),
    };
    for model in GEMINI_MODELS {
        let client = registry
            .get(model)
            .expect("Gemini gateway model registered");
        for streaming in [false, true] {
            let mut request = LlmRequest {
                system: vec![SystemContent::new("Call get_image once. Inspect the returned pixels and reply with exactly the dominant color name in uppercase. If no image is visible, reply UNKNOWN. Never guess.")],
                messages: vec![LlmMessage { source_message_id: None, role: MessageRole::User, content: vec![ContentBlock::text("Get the image and identify its color.")] }],
                provider_replay: None,
                output_replay: vec![],
                tool_availability: ToolAvailability::all(vec![ToolDefinition { defer_loading: false, name: "get_image".into(), description: "Get the image for visual inspection.".into(), input_schema: serde_json::json!({"type":"object","properties":{},"additionalProperties":false}) }]),
                max_tokens: 2048,
                effective_effort: EffectiveEffort::explicit(ModelEffort::Low),
                service_tier: EffectiveServiceTier::Standard,
                telemetry: None,
                cache_key: PromptCacheKey::ephemeral(),
            };
            let response = complete_image_probe(client.as_ref(), &request, streaming).await;
            assert!(!response.end_turn);
            let calls = response
                .content
                .iter()
                .filter_map(|block| {
                    if let ContentBlock::ToolUse { id, name, .. } = block {
                        assert_eq!(name, "get_image");
                        Some(id.clone())
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>();
            assert_eq!(calls.len(), 1);
            let Some(ProviderReplayUpdate::ChatCompletions(set)) = response.provider_replay else {
                panic!("private Gemini signature retained")
            };
            let set = set.with_owner_message_id("image-owner".into());
            let restored = serde_json::from_str::<
                phoenix_core::domain::responses_replay::ChatResponseSet,
            >(&serde_json::to_string(&set).unwrap())
            .unwrap();
            request.output_replay.push(restored.into());
            request.messages.push(LlmMessage {
                source_message_id: Some("image-owner".into()),
                role: MessageRole::Assistant,
                content: response.content,
            });
            let result = ContentBlock::ToolResult {
                tool_use_id: calls[0].clone(),
                content: if streaming {
                    String::new()
                } else {
                    "Image captured.".into()
                },
                is_error: false,
                images: vec![image.clone()],
            };
            let restored_result =
                serde_json::from_str(&serde_json::to_string(&result).unwrap()).unwrap();
            request.messages.push(LlmMessage {
                source_message_id: None,
                role: MessageRole::User,
                content: vec![restored_result],
            });
            let answer = complete_image_probe(client.as_ref(), &request, streaming).await;
            assert!(answer.end_turn);
            assert!(answer.content.iter().any(
                |block| matches!(block, ContentBlock::Text { text } if text.trim() == "MAGENTA")
            ));
            println!("{model}: streaming={streaming} tool-result image passed");
        }
    }
}

async fn complete_image_probe(
    client: &dyn phoenix_llm::LlmService,
    request: &LlmRequest,
    streaming: bool,
) -> phoenix_core::domain::llm_types::LlmResponse {
    if streaming {
        let (tx, mut rx) = tokio::sync::mpsc::channel(128);
        let drain = tokio::spawn(async move {
            while phoenix_time::timer::timeout(std::time::Duration::from_secs(660), rx.recv())
                .await
                .expect("live gateway image stream closes within its request deadline")
                .is_some()
            {}
        });
        let response = retry_while_authenticating(|| client.complete_streaming(request, &tx))
            .await
            .expect("gateway image exchange succeeds");
        drop(tx);
        drain.await.unwrap();
        response
    } else {
        retry_while_authenticating(|| client.complete(request))
            .await
            .expect("gateway image exchange succeeds")
    }
}

#[tokio::test]
#[ignore = "uses configured gateway credentials and incurs small inference charges"]
async fn gemini_gateway_streams_thought_summaries_as_progress() {
    use phoenix_core::domain::llm_types::StreamTelemetryOutputKind;

    let config = LlmConfig::from_env(std::sync::Arc::new(
        phoenix_core::runtime_env::PhoenixRuntimeEnvironment::detect(),
    ));
    let registry = ModelRegistry::new(&config);
    let efforts = [
        EffectiveEffort::native_unknown(),
        EffectiveEffort::explicit(ModelEffort::Low),
        EffectiveEffort::explicit(ModelEffort::Medium),
        EffectiveEffort::explicit(ModelEffort::High),
    ];
    for model in GEMINI_MODELS {
        let client = registry
            .get(model)
            .expect("Gemini gateway model registered");
        for effort in efforts {
            let request = LlmRequest {
                system: vec![SystemContent::new("Think carefully, then answer with only the final integer.")],
                messages: vec![LlmMessage { source_message_id: None, role: MessageRole::User, content: vec![ContentBlock::text("Find the smallest positive integer x with x mod 7 = 3, x mod 11 = 5, and x mod 13 = 4.")] }],
                provider_replay: None,
                output_replay: vec![],
                tool_availability: ToolAvailability::all(vec![]),
                max_tokens: 16_384,
                effective_effort: effort,
                service_tier: EffectiveServiceTier::Standard,
                telemetry: None,
                cache_key: PromptCacheKey::ephemeral(),
            };
            let (tx, mut rx) = tokio::sync::mpsc::channel(128);
            let drain = tokio::spawn(async move {
                let mut text = String::new();
                while let Some(chunk) =
                    phoenix_time::timer::timeout(std::time::Duration::from_secs(660), rx.recv())
                        .await
                        .expect("live gateway stream closes within its request deadline")
                {
                    if let phoenix_llm::TokenChunk::Text(delta) = chunk {
                        text.push_str(&delta);
                    }
                }
                text
            });
            let response = retry_while_authenticating(|| client.complete_streaming(&request, &tx))
                .await
                .expect("thought-summary stream succeeds");
            drop(tx);
            let streamed = drain.await.unwrap();
            let [ContentBlock::Text { text }] = response.content.as_slice() else {
                panic!("{model}: expected exactly one text block")
            };
            assert_eq!(&streamed, text, "{model}: streamed text is the answer only");
            assert!(!text.trim().is_empty(), "{model}: {effort:?}");
            let telemetry = &response.stream_telemetry;
            // Mixed = the stream carried both thought summaries (reasoning) and
            // answer text. Lower levels may answer without thinking at all.
            if effort == EffectiveEffort::explicit(ModelEffort::High) {
                assert_eq!(
                    telemetry.output_kind,
                    StreamTelemetryOutputKind::Mixed,
                    "{model}: {effort:?}"
                );
            }
            println!(
                "{model}: effort={effort:?} output_kind={:?} first_event_ms={:?} first_text_ms={:?} max_gap_ms={:?} events={} reasoning_tokens={:?}",
                telemetry.output_kind,
                telemetry.dispatch_to_first_provider_event_ms,
                telemetry.dispatch_to_first_visible_text_ms,
                telemetry.max_provider_gap_ms,
                telemetry.provider_event_count,
                response.usage.reasoning_tokens,
            );
        }
    }
}
