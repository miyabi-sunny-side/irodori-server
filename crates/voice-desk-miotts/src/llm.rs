//! OpenAI-compatible HTTP client for `llama-server` (`mio-tts-llm.service`).

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::warn;

const DEFAULT_MAX_RETRIES: u32 = 3;
const DEFAULT_RETRY_DELAY_MS: u64 = 500;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ChatSampling {
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: u32,
    pub repetition_penalty: f64,
    pub presence_penalty: f64,
    pub frequency_penalty: f64,
}

#[derive(Clone, Debug)]
pub struct LlmModelEntry {
    pub id: String,
    pub state: Option<String>,
}

#[derive(Clone)]
pub struct LlmClient {
    base_url: String,
    api_key: Option<String>,
    client: reqwest::Client,
    max_retries: u32,
    retry_delay: Duration,
}

#[must_use]
pub fn llm_root_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    base.strip_suffix("/v1")
        .map_or(base, |stripped| stripped.trim_end_matches('/'))
        .to_owned()
}

#[must_use]
pub fn resolve_chat_url(base_url: &str) -> String {
    let base = base_url.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_owned()
    } else if base.ends_with("/v1") {
        format!("{base}/chat/completions")
    } else {
        format!("{base}/v1/chat/completions")
    }
}

fn is_retryable_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 502 | 503 | 504)
}

fn extract_content(payload: &Value) -> Result<String, String> {
    let choice = payload["choices"]
        .as_array()
        .and_then(|arr| arr.first())
        .ok_or_else(|| "LLM response missing 'choices'.".to_owned())?;
    let content = choice
        .get("message")
        .and_then(|msg| msg.get("content"))
        .or_else(|| choice.get("text"))
        .unwrap_or(&Value::Null);
    if let Some(s) = content.as_str() {
        return Ok(s.to_owned());
    }
    if let Some(parts) = content.as_array() {
        let mut out = String::new();
        for part in parts {
            if let Some(s) = part.as_str() {
                out.push_str(s);
            } else if let Some(s) = part
                .get("text")
                .or_else(|| part.get("content"))
                .and_then(Value::as_str)
            {
                out.push_str(s);
            }
        }
        return Ok(out);
    }
    Ok(String::new())
}

impl LlmClient {
    pub fn new(base_url: &str, api_key: Option<String>, timeout_secs: f64) -> Self {
        let timeout = Duration::from_secs_f64(timeout_secs.max(1.0));
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(5))
            .timeout(timeout)
            .build()
            .expect("HTTP client");
        Self {
            base_url: base_url.trim().trim_end_matches('/').to_owned(),
            api_key,
            client,
            max_retries: DEFAULT_MAX_RETRIES,
            retry_delay: Duration::from_millis(DEFAULT_RETRY_DELAY_MS),
        }
    }

    #[must_use]
    pub fn with_retry(mut self, max_retries: u32, retry_delay: Duration) -> Self {
        self.max_retries = max_retries.max(1);
        self.retry_delay = retry_delay;
        self
    }

    fn apply_auth(&self, req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        match &self.api_key {
            Some(key) => req.bearer_auth(key),
            None => req,
        }
    }

    /// Queries `llama-server` router `GET /models` (falling back to `/v1/models`).
    pub async fn fetch_models(&self) -> Result<Vec<LlmModelEntry>, String> {
        let root = llm_root_url(&self.base_url);
        let url = format!("{root}/models");
        let resp = self
            .apply_auth(self.client.get(&url).timeout(Duration::from_secs(5)))
            .send()
            .await
            .map_err(|e| format!("{url}: {e}"))?;
        let resp = if resp.status() == reqwest::StatusCode::NOT_FOUND {
            let v1_url = format!("{root}/v1/models");
            self.apply_auth(self.client.get(&v1_url).timeout(Duration::from_secs(5)))
                .send()
                .await
                .map_err(|e| format!("{v1_url}: {e}"))?
        } else {
            resp
        };
        if !resp.status().is_success() {
            return Err(format!("LLM /models returned {}", resp.status()));
        }
        let payload: Value = resp
            .json()
            .await
            .map_err(|e| format!("invalid /models JSON: {e}"))?;
        let items = payload
            .get("data")
            .or_else(|| payload.get("models"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut entries = Vec::new();
        for item in items {
            let Some(id) = item
                .get("id")
                .or_else(|| item.get("model"))
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let state = item
                .get("status")
                .and_then(|s| s.get("value"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            entries.push(LlmModelEntry {
                id: id.to_owned(),
                state,
            });
        }
        Ok(entries)
    }

    /// Sends a chat completion request to `llama-server` with exponential backoff on transient failures.
    pub async fn chat(
        &self,
        model: &str,
        user_text: &str,
        params: &ChatSampling,
    ) -> Result<String, String> {
        let url = resolve_chat_url(&self.base_url);
        let payload = json!({
            "model": model,
            "messages": [{"role": "user", "content": user_text}],
            "temperature": params.temperature,
            "top_p": params.top_p,
            "max_tokens": params.max_tokens,
            "repeat_penalty": params.repetition_penalty,
            "repetition_penalty": params.repetition_penalty,
            "presence_penalty": params.presence_penalty,
            "frequency_penalty": params.frequency_penalty,
        });

        let mut last_err = String::new();
        for attempt in 0..self.max_retries {
            let req = self.apply_auth(self.client.post(&url).json(&payload));
            match req.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if is_retryable_status(status) && attempt + 1 < self.max_retries {
                        warn!(%status, attempt = attempt + 1, "retryable LLM response");
                        last_err = format!("HTTP {status}");
                        tokio::time::sleep(self.retry_delay * (1u32 << attempt)).await;
                        continue;
                    }
                    if !status.is_success() {
                        let body = resp.text().await.unwrap_or_default();
                        return Err(format!("LLM HTTP {status}: {body}"));
                    }
                    let data: Value = resp
                        .json()
                        .await
                        .map_err(|e| format!("invalid LLM JSON: {e}"))?;
                    return extract_content(&data);
                }
                Err(err) => {
                    last_err = err.to_string();
                    let retryable = err.is_timeout() || err.is_connect();
                    if retryable && attempt + 1 < self.max_retries {
                        warn!(%err, attempt = attempt + 1, "transient LLM error");
                        tokio::time::sleep(self.retry_delay * (1u32 << attempt)).await;
                        continue;
                    }
                    return Err(format!("LLM request failed: {err}"));
                }
            }
        }
        Err(format!("LLM request failed after retries: {last_err}"))
    }

    /// Unloads every active or sleeping model in `llama-server` router mode via `POST /models/unload`.
    pub async fn unload_models(&self) -> Vec<String> {
        let items = match self.fetch_models().await {
            Ok(items) => items,
            Err(err) => {
                warn!(%err, "failed to list LLM models for unload");
                return Vec::new();
            }
        };
        let root = llm_root_url(&self.base_url);
        let url = format!("{root}/models/unload");
        let mut unloaded = Vec::new();
        for item in items {
            if item.state.as_deref() == Some("unloaded") {
                continue;
            }
            let req = self.apply_auth(
                self.client
                    .post(&url)
                    .timeout(Duration::from_secs(15))
                    .json(&json!({"model": item.id})),
            );
            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    unloaded.push(item.id);
                }
                Ok(resp) if matches!(resp.status().as_u16(), 400 | 404) => {}
                Ok(resp) => {
                    warn!(model = %item.id, status = %resp.status(), "LLM unload failed");
                }
                Err(err) => {
                    warn!(model = %item.id, %err, "LLM unload request failed");
                }
            }
        }
        unloaded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_root_and_chat_urls() {
        assert_eq!(
            llm_root_url("http://127.0.0.1:7864/v1/"),
            "http://127.0.0.1:7864",
            "strips /v1"
        );
        assert_eq!(
            resolve_chat_url("http://127.0.0.1:7864/v1"),
            "http://127.0.0.1:7864/v1/chat/completions",
            "appends /chat/completions"
        );
        assert_eq!(
            resolve_chat_url("http://127.0.0.1:7864"),
            "http://127.0.0.1:7864/v1/chat/completions",
            "appends /v1/chat/completions"
        );
    }
}
