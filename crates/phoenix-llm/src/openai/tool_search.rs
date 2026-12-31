use serde::{Deserialize, Serialize};
use serde_json::Value;

use phoenix_core::domain::llm_types::{
    ContentBlock, LlmMessage, LlmRequest, MessageRole, ToolDefinition,
};
use phoenix_core::domain::tool_discovery::{
    hosted_search_call_id, native_client_search_call, ToolDiscoveryMode, ToolDiscoveryProtocol,
    TOOL_SEARCH_NAME,
};

use super::{
    InputMessageContent, InputMessagePart, InputMessageRole, LlmError, ModelSpec,
    NativeToolSearchExecution, ResponsesApiInputItem, ResponsesApiTool,
};

#[cfg(test)]
mod tests;

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ClientExecution {
    Client,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ServerExecution {
    Server,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CompletedStatus {
    Completed,
}

pub(super) fn native_mode(
    spec: &ModelSpec,
    codex: bool,
    endpoint: Option<&str>,
) -> ToolDiscoveryMode {
    if spec.source != crate::models::ModelSource::BuiltIn
        || spec.backend != crate::models::ModelBackend::OpenAIResponses
        || !super::supports_modern_responses(spec)
    {
        return ToolDiscoveryMode::Eager;
    }
    if codex {
        ToolDiscoveryMode::OpenAiClient
    } else if super::is_official_responses_route(endpoint)
        || endpoint == Some("https://ai-gateway.us1.ddbuild.io/v1/responses")
    {
        ToolDiscoveryMode::OpenAiHosted
    } else {
        ToolDiscoveryMode::Eager
    }
}

pub(super) fn validate_mode(
    spec: &ModelSpec,
    request: &LlmRequest,
    codex: bool,
    endpoint: Option<&str>,
) -> Result<(), LlmError> {
    let requested = request.tool_availability.discovery_mode();
    if matches!(
        requested,
        ToolDiscoveryMode::OpenAiHosted | ToolDiscoveryMode::OpenAiClient
    ) && requested != native_mode(spec, codex, endpoint)
    {
        return Err(LlmError::invalid_request(
            "Native tool discovery is unavailable on this model route",
        ));
    }
    Ok(())
}

fn function(tool: &ToolDefinition, defer: bool) -> ResponsesApiTool {
    let mut parameters = tool.input_schema.clone();
    omit_byte_format(&mut parameters);
    ResponsesApiTool::Function {
        name: tool.name.clone(),
        description: tool.description.clone(),
        parameters,
        defer_loading: (defer && tool.defer_loading).then_some(true),
    }
}

// Responses rejects the OpenAPI `byte` annotation, including in replayed
// tool search results. Only visit schema positions on the wire copy: a field
// named `format`, a default, or an enum value is application data.
fn omit_byte_format(schema: &mut Value) {
    let Some(object) = schema.as_object_mut() else {
        return;
    };
    if object.get("format").and_then(Value::as_str) == Some("byte") {
        object.remove("format");
        tracing::debug!("omitting unsupported byte format from OpenAI Responses tool schema");
    }
    for (key, value) in object {
        match key.as_str() {
            "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas"
            | "dependencies" => {
                if let Some(schemas) = value.as_object_mut() {
                    for child in schemas.values_mut() {
                        omit_byte_format(child);
                    }
                }
            }
            "items" if value.is_object() => omit_byte_format(value),
            "items" | "prefixItems" | "allOf" | "anyOf" | "oneOf" => {
                if let Some(schemas) = value.as_array_mut() {
                    for child in schemas {
                        omit_byte_format(child);
                    }
                }
            }
            "additionalItems"
            | "additionalProperties"
            | "unevaluatedItems"
            | "unevaluatedProperties"
            | "propertyNames"
            | "contains"
            | "not"
            | "if"
            | "then"
            | "else"
            | "contentSchema" => omit_byte_format(value),
            _ => {}
        }
    }
}

pub(super) fn request_tools(request: &LlmRequest) -> Option<Vec<ResponsesApiTool>> {
    let availability = &request.tool_availability;
    let mode = availability.discovery_mode();
    let mut tools: Vec<_> = availability
        .declarations()
        .iter()
        .filter(|tool| match mode {
            ToolDiscoveryMode::OpenAiHosted => {
                tool.name != TOOL_SEARCH_NAME && availability.is_callable(&tool.name)
            }
            ToolDiscoveryMode::OpenAiClient => tool.name != TOOL_SEARCH_NAME && !tool.defer_loading,
            ToolDiscoveryMode::Eager | ToolDiscoveryMode::Anthropic | ToolDiscoveryMode::Local => {
                true
            }
        })
        .map(|tool| function(tool, mode == ToolDiscoveryMode::OpenAiHosted))
        .collect();
    match mode {
        ToolDiscoveryMode::OpenAiHosted
            if availability
                .declarations()
                .iter()
                .any(|tool| tool.defer_loading && availability.is_callable(&tool.name)) =>
        {
            tools.push(ResponsesApiTool::Search {
                execution: NativeToolSearchExecution::Server,
            });
        }
        ToolDiscoveryMode::OpenAiClient if availability.is_callable(TOOL_SEARCH_NAME) => {
            let definition = phoenix_core::domain::tool_discovery::tool_search_definition();
            tools.push(ResponsesApiTool::Search {
                execution: NativeToolSearchExecution::Client {
                    description: definition.description,
                    parameters: definition.input_schema,
                },
            });
        }
        ToolDiscoveryMode::Eager
        | ToolDiscoveryMode::Anthropic
        | ToolDiscoveryMode::Local
        | ToolDiscoveryMode::OpenAiHosted
        | ToolDiscoveryMode::OpenAiClient => {}
    }
    (!tools.is_empty()).then_some(tools)
}

pub(super) fn translate_call(
    request: &LlmRequest,
    message: &LlmMessage,
    call_id: &str,
    name: &str,
    arguments: &Value,
) -> Option<ResponsesApiInputItem> {
    if request.tool_availability.discovery_mode() != ToolDiscoveryMode::OpenAiClient
        || name != TOOL_SEARCH_NAME
    {
        return None;
    }
    let owner = message.source_message_id.as_deref()?;
    request
        .tool_availability
        .discovery_results()
        .iter()
        .find(|result| {
            result.protocol == ToolDiscoveryProtocol::OpenAiClient
                && result.owner_message_id == owner
                && result.tool_call_id == call_id
        })?;
    Some(ResponsesApiInputItem::ToolSearchCall {
        call_id: call_id.into(),
        execution: ClientExecution::Client,
        arguments: arguments.clone(),
    })
}

pub(super) fn translate_result(
    request: &LlmRequest,
    message: &LlmMessage,
    call_id: &str,
    content: &str,
    is_error: bool,
) -> Option<Vec<ResponsesApiInputItem>> {
    if request.tool_availability.discovery_mode() != ToolDiscoveryMode::OpenAiClient {
        return None;
    }
    let result = request
        .tool_availability
        .discovery_result(message.source_message_id.as_deref()?, call_id)?;
    if result.protocol != ToolDiscoveryProtocol::OpenAiClient {
        return None;
    }
    let mut items = vec![ResponsesApiInputItem::ToolSearchOutput {
        call_id: call_id.into(),
        execution: ClientExecution::Client,
        status: CompletedStatus::Completed,
        tools: result
            .tools
            .iter()
            .map(|tool| function(tool, true))
            .collect(),
    }];
    if is_error {
        items.push(ResponsesApiInputItem::InputMessage {
            role: InputMessageRole::User,
            content: InputMessageContent::Parts(vec![InputMessagePart::InputText {
                text: format!("Tool search failed: {content}"),
                prompt_cache_breakpoint: None,
            }]),
        });
    }
    Some(items)
}

pub(super) fn hosted_discovery_items(
    request: &LlmRequest,
    message: &LlmMessage,
) -> Option<(Vec<ResponsesApiInputItem>, Vec<String>)> {
    if request.tool_availability.discovery_mode() != ToolDiscoveryMode::OpenAiHosted
        || message.role != MessageRole::Assistant
    {
        return None;
    }
    let owner = message.source_message_id.as_deref()?;
    let result = request
        .tool_availability
        .discovery_results()
        .iter()
        .find(|result| {
            result.protocol == ToolDiscoveryProtocol::OpenAiHosted
                && result.owner_message_id == owner
        })?;
    if result.tools.is_empty() {
        return None;
    }
    let names: Vec<String> = result.tools.iter().map(|tool| tool.name.clone()).collect();
    let items = vec![
        ResponsesApiInputItem::HostedToolSearchCall {
            call_id: None,
            execution: ServerExecution::Server,
            arguments: serde_json::json!({ "paths": &names }),
        },
        ResponsesApiInputItem::HostedToolSearchOutput {
            call_id: None,
            execution: ServerExecution::Server,
            status: CompletedStatus::Completed,
            tools: result
                .tools
                .iter()
                .map(|tool| function(tool, true))
                .collect(),
        },
    ];
    Some((items, names))
}

pub(super) fn validate_results(request: &LlmRequest) -> Result<(), LlmError> {
    match request.tool_availability.discovery_mode() {
        ToolDiscoveryMode::OpenAiHosted => return validate_hosted_results(request),
        ToolDiscoveryMode::OpenAiClient => {}
        ToolDiscoveryMode::Eager | ToolDiscoveryMode::Anthropic | ToolDiscoveryMode::Local => {
            return Ok(())
        }
    }
    for result in request
        .tool_availability
        .discovery_results()
        .iter()
        .filter(|result| result.protocol == ToolDiscoveryProtocol::OpenAiClient)
    {
        let owners: Vec<_> = request
            .messages
            .iter()
            .filter(|message| {
                message.source_message_id.as_deref() == Some(&result.owner_message_id)
            })
            .collect();
        let results: Vec<_> = request
            .messages
            .iter()
            .filter(|message| {
                message.source_message_id.as_deref() == Some(&result.result_message_id)
            })
            .collect();
        if owners.len()!=1 || owners[0].role != MessageRole::Assistant || results.len()!=1 || results[0].role != MessageRole::User
            || owners[0].content.iter().filter(|block| matches!(block, ContentBlock::ToolUse { id, name, input } if id == &result.tool_call_id && name == TOOL_SEARCH_NAME && input.is_object())).count()!=1
        { return Err(LlmError::invalid_request("Native tool discovery result has no authentic call/result owner")); }
        let matching: Vec<_> = results[0]
            .content
            .iter()
            .filter_map(|block| {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    is_error,
                    images,
                    ..
                } = block
                {
                    (tool_use_id == &result.tool_call_id).then_some((*is_error, images))
                } else {
                    None
                }
            })
            .collect();
        if matching.len() != 1
            || !matching[0].1.is_empty()
            || (matching[0].0 && !result.tools.is_empty())
        {
            return Err(LlmError::invalid_request(
                "Native tool discovery result is malformed",
            ));
        }
    }
    validate_private_calls(request)
}

fn validate_hosted_results(request: &LlmRequest) -> Result<(), LlmError> {
    for result in request
        .tool_availability
        .discovery_results()
        .iter()
        .filter(|result| result.protocol == ToolDiscoveryProtocol::OpenAiHosted)
    {
        let owners: Vec<_> = request
            .messages
            .iter()
            .filter(|message| {
                message.source_message_id.as_deref() == Some(result.owner_message_id.as_str())
            })
            .collect();
        if result.owner_message_id != result.result_message_id
            || result.tool_call_id != hosted_search_call_id(&result.owner_message_id)
            || result.tools.is_empty()
            || owners.len() != 1
            || owners[0].role != MessageRole::Assistant
        {
            return Err(LlmError::invalid_request(
                "Hosted tool discovery result has no authentic assistant owner",
            ));
        }
    }
    Ok(())
}

fn validate_private_calls(request: &LlmRequest) -> Result<(), LlmError> {
    for set in request
        .output_replay
        .iter()
        .filter_map(phoenix_core::domain::responses_replay::ProviderResponseSet::as_responses)
    {
        for item in &set.output_items {
            if item.get("type").and_then(Value::as_str) == Some("function_call") {
                let call_id = item.get("call_id").and_then(Value::as_str);
                let canonical_owner = set.public_content.iter().any(|block| matches!(block,
                    ContentBlock::ToolUse { id, name, .. } if Some(id.as_str())==call_id && name==TOOL_SEARCH_NAME
                ));
                let native_record =
                    request
                        .tool_availability
                        .discovery_results()
                        .iter()
                        .any(|result| {
                            result.protocol == ToolDiscoveryProtocol::OpenAiClient
                                && result.owner_message_id == set.owner_message_id
                                && Some(result.tool_call_id.as_str()) == call_id
                        });
                if !canonical_owner && !native_record {
                    continue;
                }
            }
            let Some(call) = native_client_search_call(item)
                .map_err(|_| LlmError::invalid_request("Malformed private native search call"))?
            else {
                continue;
            };
            let records = request
                .tool_availability
                .discovery_results()
                .iter()
                .filter(|result| {
                    result.protocol == ToolDiscoveryProtocol::OpenAiClient
                        && result.owner_message_id == set.owner_message_id
                        && result.tool_call_id == call.call_id
                })
                .count();
            let owners = set.public_content.iter().filter(|block| matches!(block,
                ContentBlock::ToolUse { id, name, input } if id==&call.call_id && name==TOOL_SEARCH_NAME && input==&call.arguments
            )).count();
            if records != 1 || owners != 1 {
                return Err(LlmError::invalid_request(
                    "Native search result has no authenticated discovery record",
                ));
            }
        }
    }
    Ok(())
}

pub(super) enum SearchProjection {
    Hosted,
    ClientCall { call_id: String, arguments: Value },
}

pub(super) fn append_projection(
    item: &Value,
    mode: ToolDiscoveryMode,
    content: &mut Vec<ContentBlock>,
) -> Result<bool, LlmError> {
    if mode == ToolDiscoveryMode::OpenAiClient {
        if let Some(call) = native_client_search_call(item).map_err(|_| {
            LlmError::invalid_response("Malformed native Responses tool search item")
        })? {
            content.push(ContentBlock::ToolUse {
                id: call.call_id,
                name: TOOL_SEARCH_NAME.into(),
                input: call.arguments,
            });
            return Ok(true);
        }
    }
    let Some(projection) = project_output(item)? else {
        return Ok(false);
    };
    match projection {
        SearchProjection::Hosted => {}
        SearchProjection::ClientCall { call_id, arguments } => {
            content.push(ContentBlock::ToolUse {
                id: call_id,
                name: TOOL_SEARCH_NAME.into(),
                input: arguments,
            });
        }
    }
    Ok(true)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum SearchExecution {
    Server,
    Client,
}

#[derive(Deserialize)]
struct SearchCall {
    execution: SearchExecution,
    call_id: Option<String>,
    arguments: Value,
}

#[derive(Deserialize)]
struct SearchOutput {
    execution: SearchExecution,
    call_id: Option<String>,
    status: String,
    tools: Vec<Value>,
}

pub(super) fn project_output(item: &Value) -> Result<Option<SearchProjection>, LlmError> {
    let malformed = || LlmError::invalid_response("Malformed native Responses tool search item");
    match item.get("type").and_then(Value::as_str) {
        Some("tool_search_call") => {
            let call: SearchCall = serde_json::from_value(item.clone()).map_err(|_| malformed())?;
            if !call.arguments.is_object() {
                return Err(malformed());
            }
            match call.execution {
                SearchExecution::Server if call.call_id.is_none() => {
                    tracing::debug!(
                        native_tool_search = "server_call",
                        "retaining hosted search in private Responses replay"
                    );
                    Ok(Some(SearchProjection::Hosted))
                }
                SearchExecution::Client => {
                    let call_id = call
                        .call_id
                        .filter(|id| !id.is_empty())
                        .ok_or_else(malformed)?;
                    Ok(Some(SearchProjection::ClientCall {
                        call_id,
                        arguments: call.arguments,
                    }))
                }
                SearchExecution::Server => Err(malformed()),
            }
        }
        Some("tool_search_output") => {
            let output: SearchOutput =
                serde_json::from_value(item.clone()).map_err(|_| malformed())?;
            if !matches!(output.execution, SearchExecution::Server)
                || output.call_id.is_some()
                || output.status != "completed"
                || output.tools.iter().any(|tool| {
                    !tool.is_object() || tool.get("type").and_then(Value::as_str).is_none()
                })
            {
                return Err(malformed());
            }
            tracing::debug!(
                native_tool_search = "server_output",
                loaded_tools = output.tools.len(),
                "retaining hosted search in private Responses replay"
            );
            Ok(Some(SearchProjection::Hosted))
        }
        _ => Ok(None),
    }
}
