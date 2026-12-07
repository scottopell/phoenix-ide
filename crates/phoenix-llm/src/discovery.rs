//! Model listing fetchers: the `/v1/models` shape used by provider plans and
//! the ChatGPT/Codex account catalog.

use serde::Deserialize;
use std::collections::HashSet;

/// `/v1/models` response — works for both Anthropic and `OpenAI`.
#[derive(Debug, Deserialize)]
struct ModelsResponse {
    data: Vec<ModelData>,
}

#[derive(Debug, Deserialize)]
struct ModelData {
    id: String,
}

#[derive(Debug, Deserialize)]
struct CodexModelsResponse {
    models: Vec<CodexModelData>,
}

#[derive(Debug, Deserialize)]
struct CodexModelData {
    slug: String,
}

/// Discover the model catalog available to one ChatGPT/Codex account.
///
/// The Codex backend uses `{ "models": [{ "slug": ... }] }`, which is
/// intentionally distinct from the public `OpenAI` `{ "data": [{ "id": ... }] }`
/// response. `client_version` declares the minimum Codex catalog contract that
/// Phoenix implements; it is not Phoenix's application version.
///
/// # Errors
///
/// Returns an error when the request fails, the account is rejected, or the
/// response does not satisfy the Codex model-catalog schema.
pub async fn discover_codex_models(
    access_token: &str,
    account_id: Option<&str>,
) -> Result<HashSet<String>, reqwest::Error> {
    const CODEX_CATALOG_CONTRACT_VERSION: &str = "0.153.0";
    let url = format!(
        "https://chatgpt.com/backend-api/codex/models?client_version={CODEX_CATALOG_CONTRACT_VERSION}"
    );
    let client = reqwest::Client::new();
    let mut request = client
        .get(url)
        .bearer_auth(access_token)
        .timeout(std::time::Duration::from_secs(5));
    if let Some(account_id) = account_id {
        request = request.header("chatgpt-account-id", account_id);
    }

    let response = request.send().await?.error_for_status()?;
    let models: CodexModelsResponse = response.json().await?;
    Ok(codex_model_slugs(models))
}

fn codex_model_slugs(models: CodexModelsResponse) -> HashSet<String> {
    models.models.into_iter().map(|model| model.slug).collect()
}

/// GET one `{ "data": [{ "id": ... }] }` model listing (`OpenAI` and
/// Anthropic shape), sending `headers` in order.
///
/// # Errors
///
/// Returns a description of the transport, status or parse failure.
pub async fn fetch_model_listing(
    url: &str,
    headers: &[(String, String)],
    timeout: std::time::Duration,
) -> Result<HashSet<String>, String> {
    let mut request = reqwest::Client::new().get(url).timeout(timeout);
    for (key, value) in headers {
        request = request.header(key.as_str(), value.as_str());
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(format!("models endpoint returned {}", response.status()));
    }
    let models: ModelsResponse = response.json().await.map_err(|e| e.to_string())?;
    Ok(models.data.into_iter().map(|m| m.id).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_catalog_uses_model_slugs() {
        let response: CodexModelsResponse = serde_json::from_value(serde_json::json!({
            "models": [
                { "slug": "gpt-6.2-astra", "display_name": "GPT-6.2 Astra" },
                { "slug": "gpt-6.2-sol", "display_name": "GPT-6.2 Sol" }
            ]
        }))
        .expect("Codex catalog fixture");

        assert_eq!(
            codex_model_slugs(response),
            HashSet::from(["gpt-6.2-astra".to_string(), "gpt-6.2-sol".to_string()])
        );
    }
}
