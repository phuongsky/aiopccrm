//! LLM Gateway for AI-OPC: multi-provider trait, retry, JSON extraction,
//! local vectorizer for knowledge search, and token cost calculation.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("No LLM provider configured")]
    NotConfigured,
    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("Provider error ({status}): {message}")]
    Provider { status: u16, message: String },
    #[error("Parse error: {0}")]
    Parse(String),
}

impl LlmError {
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Http(e) => e.is_timeout() || e.is_connect(),
            Self::Provider { status, .. } => matches!(*status, 429 | 500 | 502 | 503 | 504),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmResponse {
    pub text: String,
    pub model: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Clone, Default)]
pub struct LlmConfig {
    pub forced_provider: Option<String>,
    pub gemini_api_key: Option<String>,
    pub openai_api_key: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub custom_llm_url: Option<String>,
    pub custom_llm_api_key: Option<String>,
    pub custom_llm_model: Option<String>,
    pub orchestrator_model: Option<String>,
    pub temperature: f64,
    pub max_retries: u32,
    pub retry_base_ms: u64,
    pub retry_max_ms: u64,
    pub input_cost_per_mtok: f64,
    pub output_cost_per_mtok: f64,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn name(&self) -> &'static str;
    fn default_model(&self) -> &str;
    async fn complete(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        model_override: Option<&str>,
        temperature: f64,
    ) -> Result<LlmResponse, LlmError>;
}

pub fn calculate_cost_usd(
    input_tokens: u64,
    output_tokens: u64,
    input_cost_per_mtok: f64,
    output_cost_per_mtok: f64,
) -> f64 {
    (input_tokens as f64 / 1_000_000.0) * input_cost_per_mtok
        + (output_tokens as f64 / 1_000_000.0) * output_cost_per_mtok
}

pub async fn complete_with_retry(
    provider: &dyn LlmProvider,
    system_prompt: &str,
    user_prompt: &str,
    model_override: Option<&str>,
    cfg: &LlmConfig,
) -> Result<LlmResponse, LlmError> {
    let mut attempt = 0;
    let mut delay_ms = cfg.retry_base_ms.max(200);

    loop {
        match provider
            .complete(system_prompt, user_prompt, model_override, cfg.temperature)
            .await
        {
            Ok(resp) => return Ok(resp),
            Err(err) if attempt < cfg.max_retries && err.is_transient() => {
                attempt += 1;
                tracing::warn!(
                    provider = provider.name(),
                    attempt,
                    delay_ms,
                    "Transient LLM error: {err}; retrying"
                );
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
                delay_ms = (delay_ms * 2).min(cfg.retry_max_ms.max(1000));
            }
            Err(err) => return Err(err),
        }
    }
}

pub async fn fetch_custom_llm_models(base_url: &str, api_key: Option<&str>) -> Vec<String> {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Vec::new();
    }
    let models_url = if let Some(prefix) = trimmed.strip_suffix("/chat/completions") {
        format!("{prefix}/models")
    } else if trimmed.ends_with("/v1") {
        format!("{trimmed}/models")
    } else {
        format!("{trimmed}/v1/models")
    };

    let client = Client::builder()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap_or_else(|_| Client::new());

    let mut req = client.get(&models_url).header("accept", "application/json");
    if let Some(key) = api_key.map(str::trim).filter(|k| !k.is_empty()) {
        req = req.bearer_auth(key);
    }

    let Ok(resp) = req.send().await else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(json) = resp.json::<serde_json::Value>().await else {
        return Vec::new();
    };

    let mut out = Vec::new();
    if let Some(arr) = json.get("data").and_then(|v| v.as_array()) {
        for item in arr {
            if let Some(id) = item.get("id").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                if !out.iter().any(|x| x == id) {
                    out.push(id.to_string());
                }
            }
        }
    }
    if let Some(arr) = json.get("models").and_then(|v| v.as_array()) {
        for item in arr {
            let name = item
                .get("id")
                .or_else(|| item.get("name"))
                .or_else(|| item.get("model"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(n) = name {
                if !out.iter().any(|x| x == n) {
                    out.push(n.to_string());
                }
            }
        }
    }
    out
}

pub fn sanitize_provider_error(raw: &str) -> String {
    fn unwrap_json(text: &str, depth: u8) -> Option<String> {
        if depth > 3 {
            return None;
        }
        let trimmed = text.trim();
        let start = trimmed.find('{')?;
        let end = trimmed.rfind('}')?;
        if end <= start {
            return None;
        }
        let parsed: serde_json::Value = serde_json::from_str(&trimmed[start..=end]).ok()?;
        let extracted = parsed
            .get("error")
            .and_then(|e| e.get("message").or_else(|| e.get("detail")).or(Some(e)))
            .and_then(|v| v.as_str())
            .or_else(|| parsed.get("message").and_then(|v| v.as_str()))
            .or_else(|| parsed.get("detail").and_then(|v| v.as_str()))?;
        let trimmed_ext = extracted.trim();
        if trimmed_ext.is_empty() {
            return None;
        }
        Some(unwrap_json(trimmed_ext, depth + 1).unwrap_or_else(|| trimmed_ext.to_string()))
    }

    unwrap_json(raw, 0).unwrap_or_else(|| raw.trim().to_string())
}

pub fn resolve_provider(cfg: &LlmConfig) -> Result<Arc<dyn LlmProvider>, LlmError> {
    let client = Client::builder()
        .timeout(Duration::from_secs(90))
        .build()
        .unwrap_or_else(|_| Client::new());

    if let Some(forced) = cfg.forced_provider.as_deref() {
        match forced.trim().to_lowercase().as_str() {
            "custom" => {
                if let Some(url) = non_empty(&cfg.custom_llm_url) {
                    let model = non_empty(&cfg.orchestrator_model)
                        .or_else(|| non_empty(&cfg.custom_llm_model))
                        .map(str::to_string)
                        .unwrap_or_else(|| "llama3".into());
                    return Ok(Arc::new(OpenAiCompatibleProvider {
                        client,
                        base_url: url.trim_end_matches('/').to_string(),
                        api_key: cfg.custom_llm_api_key.clone().unwrap_or_else(|| "local-key".into()),
                        model,
                        provider_name: "custom",
                    }));
                }
            }
            "gemini" => {
                if let Some(key) = non_empty(&cfg.gemini_api_key) {
                    return Ok(Arc::new(GeminiProvider {
                        client,
                        api_key: key.to_string(),
                        model: cfg
                            .orchestrator_model
                            .clone()
                            .unwrap_or_else(|| "gemini-2.5-flash".into()),
                    }));
                }
            }
            "openai" => {
                if let Some(key) = non_empty(&cfg.openai_api_key) {
                    return Ok(Arc::new(OpenAiCompatibleProvider {
                        client,
                        base_url: "https://api.openai.com/v1".into(),
                        api_key: key.to_string(),
                        model: cfg
                            .orchestrator_model
                            .clone()
                            .unwrap_or_else(|| "gpt-4o".into()),
                        provider_name: "openai",
                    }));
                }
            }
            "anthropic" => {
                if let Some(key) = non_empty(&cfg.anthropic_api_key) {
                    return Ok(Arc::new(AnthropicProvider {
                        client,
                        api_key: key.to_string(),
                        model: cfg
                            .orchestrator_model
                            .clone()
                            .unwrap_or_else(|| "claude-3-5-sonnet-20241022".into()),
                    }));
                }
            }
            _ => {}
        }
    }

    // Auto-detect order matching .env.example:
    // 1. CUSTOM_LLM_URL -> 2. GEMINI_API_KEY -> 3. OPENAI_API_KEY -> 4. ANTHROPIC_API_KEY
    if let Some(url) = non_empty(&cfg.custom_llm_url) {
        let model = non_empty(&cfg.orchestrator_model)
            .or_else(|| non_empty(&cfg.custom_llm_model))
            .map(str::to_string)
            .unwrap_or_else(|| "llama3".into());
        return Ok(Arc::new(OpenAiCompatibleProvider {
            client,
            base_url: url.trim_end_matches('/').to_string(),
            api_key: cfg.custom_llm_api_key.clone().unwrap_or_else(|| "local-key".into()),
            model,
            provider_name: "custom",
        }));
    }
    if let Some(key) = non_empty(&cfg.gemini_api_key) {
        return Ok(Arc::new(GeminiProvider {
            client,
            api_key: key.to_string(),
            model: cfg
                .orchestrator_model
                .clone()
                .unwrap_or_else(|| "gemini-2.5-flash".into()),
        }));
    }
    if let Some(key) = non_empty(&cfg.openai_api_key) {
        return Ok(Arc::new(OpenAiCompatibleProvider {
            client,
            base_url: "https://api.openai.com/v1".into(),
            api_key: key.to_string(),
            model: cfg
                .orchestrator_model
                .clone()
                .unwrap_or_else(|| "gpt-4o".into()),
            provider_name: "openai",
        }));
    }
    if let Some(key) = non_empty(&cfg.anthropic_api_key) {
        return Ok(Arc::new(AnthropicProvider {
            client,
            api_key: key.to_string(),
            model: cfg
                .orchestrator_model
                .clone()
                .unwrap_or_else(|| "claude-3-5-sonnet-20241022".into()),
        }));
    }

    Err(LlmError::NotConfigured)
}

fn non_empty(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

// ---- Providers -----------------------------------------------------------

pub struct OpenAiCompatibleProvider {
    pub client: Client,
    pub base_url: String,
    pub api_key: String,
    pub model: String,
    pub provider_name: &'static str,
}

#[async_trait]
impl LlmProvider for OpenAiCompatibleProvider {
    fn name(&self) -> &'static str {
        self.provider_name
    }

    fn default_model(&self) -> &str {
        &self.model
    }

    async fn complete(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        model_override: Option<&str>,
        temperature: f64,
    ) -> Result<LlmResponse, LlmError> {
        let model = model_override.unwrap_or(&self.model);
        let url = format!("{}/chat/completions", self.base_url);
        let body = serde_json::json!({
            "model": model,
            "temperature": temperature,
            "messages": [
                { "role": "system", "content": system_prompt },
                { "role": "user", "content": user_prompt }
            ]
        });

        let resp = self
            .client
            .post(&url)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let msg = resp.text().await.unwrap_or_default();
            return Err(LlmError::Provider {
                status: status.as_u16(),
                message: msg,
            });
        }

        let val: serde_json::Value = resp.json().await?;
        let text = val["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let input_tokens = val["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
        let output_tokens = val["usage"]["completion_tokens"].as_u64().unwrap_or(0);

        Ok(LlmResponse {
            text,
            model: model.to_string(),
            input_tokens,
            output_tokens,
        })
    }
}

pub struct GeminiProvider {
    pub client: Client,
    pub api_key: String,
    pub model: String,
}

#[async_trait]
impl LlmProvider for GeminiProvider {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn default_model(&self) -> &str {
        &self.model
    }

    async fn complete(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        model_override: Option<&str>,
        temperature: f64,
    ) -> Result<LlmResponse, LlmError> {
        let model = model_override.unwrap_or(&self.model);
        let url = format!(
            "https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent?key={}",
            self.api_key
        );
        let body = serde_json::json!({
            "systemInstruction": { "parts": [{ "text": system_prompt }] },
            "contents": [{ "role": "user", "parts": [{ "text": user_prompt }] }],
            "generationConfig": { "temperature": temperature }
        });

        let resp = self.client.post(&url).json(&body).send().await?;
        let status = resp.status();
        if !status.is_success() {
            let msg = resp.text().await.unwrap_or_default();
            return Err(LlmError::Provider {
                status: status.as_u16(),
                message: msg,
            });
        }

        let val: serde_json::Value = resp.json().await?;
        let text = val["candidates"][0]["content"]["parts"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let input_tokens = val["usageMetadata"]["promptTokenCount"].as_u64().unwrap_or(0);
        let output_tokens = val["usageMetadata"]["candidatesTokenCount"]
            .as_u64()
            .unwrap_or(0);

        Ok(LlmResponse {
            text,
            model: model.to_string(),
            input_tokens,
            output_tokens,
        })
    }
}

pub struct AnthropicProvider {
    pub client: Client,
    pub api_key: String,
    pub model: String,
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn name(&self) -> &'static str {
        "anthropic"
    }

    fn default_model(&self) -> &str {
        &self.model
    }

    async fn complete(
        &self,
        system_prompt: &str,
        user_prompt: &str,
        model_override: Option<&str>,
        temperature: f64,
    ) -> Result<LlmResponse, LlmError> {
        let model = model_override.unwrap_or(&self.model);
        let body = serde_json::json!({
            "model": model,
            "max_tokens": 4096,
            "temperature": temperature,
            "system": system_prompt,
            "messages": [{ "role": "user", "content": user_prompt }]
        });

        let resp = self
            .client
            .post("https://api.anthropic.com/v1/messages")
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await?;

        let status = resp.status();
        if !status.is_success() {
            let msg = resp.text().await.unwrap_or_default();
            return Err(LlmError::Provider {
                status: status.as_u16(),
                message: msg,
            });
        }

        let val: serde_json::Value = resp.json().await?;
        let text = val["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        let input_tokens = val["usage"]["input_tokens"].as_u64().unwrap_or(0);
        let output_tokens = val["usage"]["output_tokens"].as_u64().unwrap_or(0);

        Ok(LlmResponse {
            text,
            model: model.to_string(),
            input_tokens,
            output_tokens,
        })
    }
}

// ---- JSON Extractor ------------------------------------------------------

/// Extract a JSON value from raw LLM output (handles ```json ... ``` fences).
pub fn extract_json_value(raw: &str) -> Result<serde_json::Value, LlmError> {
    let trimmed = raw.trim();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
        return Ok(v);
    }

    if let Some(start) = trimmed.find("```json") {
        let rest = &trimmed[start + 7..];
        if let Some(end) = rest.find("```") {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(rest[..end].trim()) {
                return Ok(v);
            }
        }
    }

    if let (Some(obj_start), Some(obj_end)) = (trimmed.find('{'), trimmed.rfind('}')) {
        if obj_end > obj_start {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&trimmed[obj_start..=obj_end]) {
                return Ok(v);
            }
        }
    }

    if let (Some(arr_start), Some(arr_end)) = (trimmed.find('['), trimmed.rfind(']')) {
        if arr_end > arr_start {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&trimmed[arr_start..=arr_end]) {
                return Ok(v);
            }
        }
    }

    Err(LlmError::Parse("No valid JSON found in LLM response".into()))
}

// ---- Local Vectorizer (for Knowledge Base semantic search) ---------------

const EMBED_DIM: usize = 128;

/// Deterministic 128-dim L2-normalized character/word n-gram hash embedding.
pub fn local_embed(text: &str) -> Vec<f64> {
    let mut vec = vec![0.0_f64; EMBED_DIM];
    let lower = text.to_lowercase();
    for token in lower.split(|c: char| !c.is_alphanumeric()) {
        if token.is_empty() {
            continue;
        }
        let h = fnv1a(token.as_bytes());
        let idx = (h as usize) % EMBED_DIM;
        vec[idx] += 1.0;

        let chars: Vec<char> = token.chars().collect();
        for w in chars.windows(3) {
            let tri: String = w.iter().collect();
            let th = fnv1a(tri.as_bytes());
            vec[(th as usize) % EMBED_DIM] += 0.5;
        }
    }
    let norm = vec.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm > 0.0 {
        for v in &mut vec {
            *v /= norm;
        }
    }
    vec
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    if a.is_empty() || b.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b.iter()).map(|(x, y)| x * y).sum()
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in bytes {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_extractor_parses_fenced_json() {
        let raw = "Here is the plan:\n```json\n{\"tasks\":[{\"title\":\"Test\"}]}\n```";
        let v = extract_json_value(raw).unwrap();
        assert_eq!(v["tasks"][0]["title"], "Test");
    }

    #[test]
    fn local_embed_similarity_works() {
        let a = local_embed("hotel room pricing policy");
        let b = local_embed("hotel room pricing rules");
        let c = local_embed("quantum physics rocket");
        assert!(cosine_similarity(&a, &b) > cosine_similarity(&a, &c));
    }
}
