//! Pure Rust `ComfyUI` HTTP/WebSocket client for Irodori-TTS (`comfy-router` or direct `ComfyUI`).
//!
//! Talks to standard `ComfyUI` API endpoints:
//! - `GET /object_info/IrodoriTTSGenerate` and `GET /system_stats` for capability probing
//! - `POST /upload/image` (`subfolder=irodori_references`) for reference audio upload
//! - `POST /prompt` with a canonical UUID v4 `prompt_id`
//! - `GET /ws?clientId=<uuid>` (best-effort) + `GET /history/{prompt_id}` polling for completion
//! - `GET /view` for downloading generated WAV output
//! - `POST /interrupt` (with `{"prompt_id": ...}`) on cancellation
//! - `POST /free` (`{"unload_models": true, "free_memory": true}`) for VRAM release

use std::{collections::BTreeMap, fmt::Write as _, time::Duration};

use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message as WsMessage;
use uuid::Uuid;

use crate::generation::{Runtime, prefer_bf16};

pub const DEFAULT_URL: &str = "http://127.0.0.1:8187";
pub const REFERENCE_SUBFOLDER: &str = "irodori_references";

const WS_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);
const POLL_INTERVAL_HTTP: Duration = Duration::from_millis(100);
const POLL_INTERVAL_WS_FALLBACK: Duration = Duration::from_millis(250);
const MAX_MISSING_QUEUE_POLLS: u32 = 8;

/// Reference to a saved audio file returned by `ComfyUI` `IrodoriTTSSaveAudio` in `ui.audio`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComfyAudioRef {
    pub filename: String,
    pub subfolder: String,
    pub file_type: String,
}

/// Completed workflow execution result from `ComfyUI`.
#[derive(Clone, Debug)]
pub struct ExecutedWorkflow {
    pub prompt_id: String,
    pub wavs: Vec<Vec<u8>>,
    pub outputs: Vec<ComfyAudioRef>,
}

/// HTTP/WebSocket client for a `ComfyUI` or `comfy-router` endpoint.
#[derive(Clone)]
pub struct Engine {
    url: String,
    client: reqwest::Client,
}

#[derive(Debug)]
pub enum EngineError {
    /// The `ComfyUI` endpoint could not be reached or lacks `IrodoriTTSGenerate`.
    Unavailable(String),
    /// The connection broke, the prompt vanished, or the reply could not be read.
    Died(String),
    /// `ComfyUI` rejected the prompt or reported an execution exception.
    Failed {
        error_type: String,
        error: String,
        trace: String,
    },
}

/// Sends `POST /interrupt` and `POST /queue` delete if dropped while a prompt is still in-flight.
struct PromptInterruptGuard {
    client: reqwest::Client,
    url: String,
    prompt_id: String,
    armed: bool,
}

impl PromptInterruptGuard {
    fn new(client: reqwest::Client, url: String, prompt_id: String) -> Self {
        Self {
            client,
            url,
            prompt_id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PromptInterruptGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let client = self.client.clone();
        let url = self.url.clone();
        let prompt_id = self.prompt_id.clone();
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = client
                    .post(format!("{url}/queue"))
                    .json(&json!({ "delete": [prompt_id] }))
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await;
                let _ = client
                    .post(format!("{url}/interrupt"))
                    .json(&json!({ "prompt_id": prompt_id }))
                    .timeout(Duration::from_secs(5))
                    .send()
                    .await;
            });
        }
    }
}

impl Engine {
    pub fn new(url: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').to_owned(),
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .build()
                .expect("HTTP client"),
        }
    }

    /// The `ComfyUI` / `comfy-router` endpoint at `IRODORI_ENGINE_URL`, or local `comfy-router`.
    pub fn from_env() -> Self {
        Self::new(&std::env::var("IRODORI_ENGINE_URL").unwrap_or_else(|_| DEFAULT_URL.into()))
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Probes `/object_info/IrodoriTTSGenerate` and `/system_stats` to derive runtime capabilities.
    pub async fn probe_runtime(&self) -> Result<Runtime, EngineError> {
        let obj_url = format!("{}/object_info/IrodoriTTSGenerate", self.url);
        let obj_resp = self
            .client
            .get(&obj_url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| classify_transport_error(&obj_url, &error))?;
        let status = obj_resp.status();
        let body = obj_resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{obj_url}: {error}")))?;
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE || status.is_server_error() {
            return Err(EngineError::Unavailable(format!(
                "{obj_url}: HTTP {status}"
            )));
        }
        if !status.is_success() {
            return Err(EngineError::Unavailable(format!(
                "{obj_url}: HTTP {status}"
            )));
        }
        let object_info: Value = serde_json::from_slice(&body)
            .map_err(|error| EngineError::Died(format!("{obj_url}: unreadable JSON: {error}")))?;

        let stats_url = format!("{}/system_stats", self.url);
        let system_stats = match self
            .client
            .get(&stats_url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => resp.json::<Value>().await.ok(),
            _ => None,
        };

        let mut runtime = parse_runtime_info(&object_info, system_stats.as_ref())
            .map_err(EngineError::Unavailable)?;
        prefer_bf16(&mut runtime);
        Ok(runtime)
    }

    /// Uploads a reference audio file into `ComfyUI`'s `input/irodori_references` directory
    /// and returns the stored filename.
    pub async fn upload_reference(
        &self,
        bytes: Vec<u8>,
        extension: &str,
    ) -> Result<String, EngineError> {
        let filename = reference_upload_name(&bytes, extension);
        let url = format!("{}/upload/image", self.url);
        let part = reqwest::multipart::Part::bytes(bytes).file_name(filename.clone());
        let form = reqwest::multipart::Form::new()
            .text("type", "input")
            .text("subfolder", REFERENCE_SUBFOLDER)
            .text("overwrite", "true")
            .part("image", part);
        let resp = self
            .client
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|error| classify_transport_error(&url, &error))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Err(EngineError::Unavailable(format!("{url}: HTTP {status}")));
        }
        if !status.is_success() {
            return Err(EngineError::Failed {
                error_type: "UploadError".to_owned(),
                error: format!(
                    "参照音声のアップロードに失敗しました (HTTP {status}): {}",
                    String::from_utf8_lossy(&body)
                ),
                trace: String::from_utf8_lossy(&body).into_owned(),
            });
        }
        let parsed: Value = serde_json::from_slice(&body)
            .map_err(|error| EngineError::Died(format!("{url}: unreadable JSON: {error}")))?;
        let name = parsed["name"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&filename);
        Ok(name.to_owned())
    }

    /// Submits a workflow graph to `/prompt`, waits for completion via WebSocket / `/history/{id}`,
    /// and downloads each WAV file via `/view`.
    pub async fn execute_workflow(
        &self,
        workflow: &Value,
        save_node_ids: &[String],
    ) -> Result<ExecutedWorkflow, EngineError> {
        let client_id = Uuid::new_v4().to_string();
        let requested_prompt_id = Uuid::new_v4().to_string();

        // Connect WebSocket before posting /prompt when supported (direct ComfyUI or WS mock).
        // comfy-router does not expose /ws, so a handshake refusal falls back immediately to HTTP polling.
        let mut ws_stream = if let Some(ws) = ws_url(&self.url, &client_id) {
            tokio::time::timeout(WS_CONNECT_TIMEOUT, tokio_tungstenite::connect_async(&ws))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|(stream, _)| stream)
        } else {
            None
        };

        let prompt_url = format!("{}/prompt", self.url);
        let resp = self
            .client
            .post(&prompt_url)
            .json(&json!({
                "prompt": workflow,
                "client_id": client_id,
                "prompt_id": requested_prompt_id,
            }))
            .send()
            .await
            .map_err(|error| classify_transport_error(&prompt_url, &error))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{prompt_url}: {error}")))?;
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Err(EngineError::Unavailable(format!(
                "{prompt_url}: HTTP {status}"
            )));
        }
        let parsed: Value = serde_json::from_slice(&body).map_err(|error| {
            EngineError::Died(format!("{prompt_url}: unreadable JSON: {error}"))
        })?;
        if !status.is_success() {
            let (error_type, error, trace) = extract_prompt_error(&parsed);
            return Err(EngineError::Failed {
                error_type,
                error,
                trace,
            });
        }
        let prompt_id = parsed["prompt_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(&requested_prompt_id)
            .to_owned();

        let mut interrupt_guard =
            PromptInterruptGuard::new(self.client.clone(), self.url.clone(), prompt_id.clone());

        let outputs = self
            .wait_for_outputs(&prompt_id, save_node_ids, &mut ws_stream)
            .await?;
        interrupt_guard.disarm();

        let mut wavs = Vec::with_capacity(outputs.len());
        for audio_ref in &outputs {
            let wav = self.fetch_audio(audio_ref).await?;
            wavs.push(wav);
        }

        Ok(ExecutedWorkflow {
            prompt_id,
            wavs,
            outputs,
        })
    }

    async fn wait_for_outputs(
        &self,
        prompt_id: &str,
        save_node_ids: &[String],
        ws_stream: &mut Option<
            tokio_tungstenite::WebSocketStream<
                tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
            >,
        >,
    ) -> Result<Vec<ComfyAudioRef>, EngineError> {
        let mut missing_queue_polls = 0u32;

        loop {
            if let Some(entry) = self.fetch_history_entry(prompt_id).await? {
                return resolve_history_outputs(&entry, save_node_ids);
            }

            if let Some(ws) = ws_stream.as_mut() {
                match tokio::time::timeout(POLL_INTERVAL_WS_FALLBACK, ws.next()).await {
                    Ok(Some(Ok(WsMessage::Text(text)))) => match parse_ws_event(&text, prompt_id) {
                        WsEvent::Finished => {
                            if let Some(entry) = self.fetch_history_entry(prompt_id).await? {
                                return resolve_history_outputs(&entry, save_node_ids);
                            }
                        }
                        WsEvent::Error {
                            error_type,
                            error,
                            trace,
                        } => {
                            return Err(EngineError::Failed {
                                error_type,
                                error,
                                trace,
                            });
                        }
                        WsEvent::Interrupted => {
                            return Err(EngineError::Died("生成が中断されました。".to_owned()));
                        }
                        WsEvent::Ignore => {}
                    },
                    Ok(Some(Ok(WsMessage::Close(_)) | Err(_)) | None) => {
                        // WS disconnected; switch to pure HTTP polling so transient WS closures
                        // do not abort an active prompt, while real server death is caught below.
                        *ws_stream = None;
                    }
                    Ok(Some(Ok(_))) | Err(_) => {}
                }
            } else {
                tokio::time::sleep(POLL_INTERVAL_HTTP).await;
                if let Some(entry) = self.fetch_history_entry(prompt_id).await? {
                    return resolve_history_outputs(&entry, save_node_ids);
                }
                if self.is_prompt_in_queue(prompt_id).await? {
                    missing_queue_polls = 0;
                } else {
                    missing_queue_polls += 1;
                    if missing_queue_polls >= MAX_MISSING_QUEUE_POLLS {
                        if let Some(entry) = self.fetch_history_entry(prompt_id).await? {
                            return resolve_history_outputs(&entry, save_node_ids);
                        }
                        return Err(EngineError::Died(format!(
                            "ComfyUI からジョブ {prompt_id} が消失しました。"
                        )));
                    }
                }
            }
        }
    }

    async fn fetch_history_entry(&self, prompt_id: &str) -> Result<Option<Value>, EngineError> {
        let url = format!("{}/history/{prompt_id}", self.url);
        let resp = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        if !status.is_success() {
            return Err(EngineError::Died(format!("{url}: HTTP {status}")));
        }
        let parsed: Value = serde_json::from_slice(&body)
            .map_err(|error| EngineError::Died(format!("{url}: unreadable JSON: {error}")))?;
        Ok(parsed.get(prompt_id).cloned())
    }

    async fn is_prompt_in_queue(&self, prompt_id: &str) -> Result<bool, EngineError> {
        let url = format!("{}/queue", self.url);
        let resp = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(10))
            .send()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        if !resp.status().is_success() {
            return Ok(true);
        }
        let body = resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
            return Ok(true);
        };
        Ok(queue_contains_prompt(&parsed, prompt_id))
    }

    async fn fetch_audio(&self, audio: &ComfyAudioRef) -> Result<Vec<u8>, EngineError> {
        let url = format!(
            "{}/view?filename={}&subfolder={}&type={}",
            self.url,
            percent_encode_query(&audio.filename),
            percent_encode_query(&audio.subfolder),
            percent_encode_query(&audio.file_type),
        );
        let resp = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        let status = resp.status();
        let bytes = resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        if !status.is_success() {
            return Err(EngineError::Died(format!("{url}: HTTP {status}")));
        }
        Ok(bytes.to_vec())
    }

    /// Sends `POST /interrupt` to stop an in-flight `ComfyUI` prompt.
    pub async fn interrupt(&self, prompt_id: Option<&str>) -> Result<(), EngineError> {
        let url = format!("{}/interrupt", self.url);
        let mut req = self.client.post(&url).timeout(Duration::from_secs(10));
        if let Some(id) = prompt_id {
            req = req.json(&json!({ "prompt_id": id }));
        }
        let resp = req
            .send()
            .await
            .map_err(|error| classify_transport_error(&url, &error))?;
        if !resp.status().is_success() {
            return Err(EngineError::Died(format!("{url}: HTTP {}", resp.status())));
        }
        Ok(())
    }

    /// Sends `POST /free` to unload models and release GPU memory.
    pub async fn free(&self) -> Result<Value, EngineError> {
        let url = format!("{}/free", self.url);
        let resp = self
            .client
            .post(&url)
            .json(&json!({
                "unload_models": true,
                "free_memory": true,
            }))
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .map_err(|error| classify_transport_error(&url, &error))?;
        let status = resp.status();
        let body = resp
            .bytes()
            .await
            .map_err(|error| EngineError::Died(format!("{url}: {error}")))?;
        if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
            return Err(EngineError::Unavailable(format!("{url}: HTTP {status}")));
        }
        if !status.is_success() {
            return Err(EngineError::Died(format!("{url}: HTTP {status}")));
        }
        Ok(serde_json::from_slice(&body).unwrap_or_else(|_| json!({"ok": true})))
    }
}

fn classify_transport_error(url: &str, error: &reqwest::Error) -> EngineError {
    if error.is_connect() {
        EngineError::Unavailable(format!("{url}: {error}"))
    } else {
        EngineError::Died(format!("{url}: {error}"))
    }
}

/// Converts an HTTP(S) `ComfyUI` base URL to its `/ws?clientId=...` WebSocket URL.
pub fn ws_url(base_http_url: &str, client_id: &str) -> Option<String> {
    let trimmed = base_http_url.trim_end_matches('/');
    let rest = if let Some(rest) = trimmed.strip_prefix("http://") {
        format!("ws://{rest}")
    } else if let Some(rest) = trimmed.strip_prefix("https://") {
        format!("wss://{rest}")
    } else {
        return None;
    };
    Some(format!(
        "{rest}/ws?clientId={}",
        percent_encode_query(client_id)
    ))
}

/// Produces a deterministic filename (`vd-ref-<32hex>.<ext>`) for uploading reference audio.
pub fn reference_upload_name(bytes: &[u8], extension: &str) -> String {
    let ext = sanitize_extension(extension);
    let digest = fnv1a_128_hex(bytes);
    format!("vd-ref-{digest}.{ext}")
}

fn sanitize_extension(raw: &str) -> String {
    let clean: String = raw
        .trim()
        .trim_start_matches('.')
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .take(8)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() {
        "wav".to_owned()
    } else {
        clean
    }
}

fn fnv1a_128_hex(bytes: &[u8]) -> String {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET;
    for &byte in bytes {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}

/// Percent-encodes a single URL query parameter value per RFC 3986 unreserved characters.
pub fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// Extracts COMBO options from either `ComfyUI` v3 (`["COMBO", {"options": [...]}]`)
/// or legacy (`[[...], {...}]`) `object_info` schemas.
fn combo_options(spec: &Value) -> Vec<String> {
    if let Some(opts) = spec
        .get(1)
        .and_then(|meta| meta.get("options"))
        .and_then(Value::as_array)
    {
        return opts
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
    }
    if let Some(opts) = spec.get(0).and_then(Value::as_array) {
        return opts
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
    }
    Vec::new()
}

/// Infers CUDA compute capability from `/system_stats` device list.
pub fn infer_cuda_capability(system_stats: &Value) -> Option<(u32, u32)> {
    let devices = system_stats.get("devices")?.as_array()?;
    let mut best: Option<(u32, u32)> = None;
    for dev in devices {
        let is_cuda = dev
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|t| t.eq_ignore_ascii_case("cuda"));
        if !is_cuda {
            continue;
        }
        let name = dev
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_ascii_uppercase();
        let cap = if name.contains("RTX 50")
            || name.contains("RTX 40")
            || name.contains("RTX 30")
            || name.contains("A100")
            || name.contains("A6000")
            || name.contains("H100")
            || name.contains("L40")
        {
            (8, 6)
        } else if name.contains("RTX 20") || name.contains("GTX 16") || name.contains("T4") {
            (7, 5)
        } else {
            (8, 0)
        };
        best = Some(match best {
            Some(prev) if prev >= cap => prev,
            _ => cap,
        });
    }
    best
}

/// Derives `voice-desk` [`Runtime`] capabilities from `ComfyUI` `/object_info/IrodoriTTSGenerate`
/// and optional `/system_stats`.
pub fn parse_runtime_info(
    object_info: &Value,
    system_stats: Option<&Value>,
) -> Result<Runtime, String> {
    let Some(node) = object_info.get("IrodoriTTSGenerate") else {
        return Err("ComfyUI に IrodoriTTSGenerate ノードが見つかりません。".to_owned());
    };
    let required = &node["input"]["required"];
    let node_devices = combo_options(&required["device"]);
    let node_precisions = combo_options(&required["precision"]);

    let cuda_capability = system_stats.and_then(infer_cuda_capability);
    let stats_has_devices = system_stats
        .and_then(|s| s.get("devices"))
        .and_then(Value::as_array)
        .is_some();
    let has_cuda = if stats_has_devices {
        cuda_capability.is_some()
    } else {
        node_devices.iter().any(|d| d == "cuda")
    };

    let mut devices = Vec::new();
    if has_cuda && (node_devices.is_empty() || node_devices.iter().any(|d| d == "cuda")) {
        devices.push("cuda".to_owned());
    }
    if node_devices.is_empty() || node_devices.iter().any(|d| d == "cpu") || devices.is_empty() {
        devices.push("cpu".to_owned());
    }

    let mut precisions = BTreeMap::new();
    for device in &devices {
        if device == "cuda" {
            let list = if node_precisions.is_empty() {
                vec!["bf16".to_owned(), "fp32".to_owned()]
            } else {
                node_precisions.clone()
            };
            precisions.insert(device.clone(), list);
        } else {
            precisions.insert(device.clone(), vec!["fp32".to_owned()]);
        }
    }

    Ok(Runtime {
        devices,
        precisions,
        max_candidates: 32,
        cuda_capability,
    })
}

#[derive(Debug, PartialEq, Eq)]
enum WsEvent {
    Finished,
    Interrupted,
    Error {
        error_type: String,
        error: String,
        trace: String,
    },
    Ignore,
}

fn parse_ws_event(raw: &str, prompt_id: &str) -> WsEvent {
    let Ok(msg) = serde_json::from_str::<Value>(raw) else {
        return WsEvent::Ignore;
    };
    let Some(kind) = msg.get("type").and_then(Value::as_str) else {
        return WsEvent::Ignore;
    };
    let data = &msg["data"];
    if data.get("prompt_id").and_then(Value::as_str) != Some(prompt_id) {
        return WsEvent::Ignore;
    }
    match kind {
        "execution_success" => WsEvent::Finished,
        "executing" if data.get("node").is_some_and(Value::is_null) => WsEvent::Finished,
        "execution_interrupted" => WsEvent::Interrupted,
        "execution_error" => {
            let (error_type, error, trace) = extract_execution_error_fields(data);
            WsEvent::Error {
                error_type,
                error,
                trace,
            }
        }
        _ => WsEvent::Ignore,
    }
}

fn extract_execution_error_fields(data: &Value) -> (String, String, String) {
    let error_type = data["exception_type"]
        .as_str()
        .unwrap_or("ExecutionError")
        .to_owned();
    let error = data["exception_message"]
        .as_str()
        .unwrap_or("ComfyUI 実行エラーが発生しました。")
        .to_owned();
    let trace = data["traceback"]
        .as_array()
        .map(|lines| {
            lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{error_type}: {error}"));
    (error_type, error, trace)
}

/// Extracts an execution error from a `ComfyUI` `/history/{prompt_id}` entry if present.
pub fn extract_history_error(entry: &Value) -> Option<(String, String, String)> {
    let status = &entry["status"];
    if let Some(messages) = status.get("messages").and_then(Value::as_array) {
        for item in messages {
            if item.get(0).and_then(Value::as_str) == Some("execution_error")
                && let Some(data) = item.get(1)
            {
                return Some(extract_execution_error_fields(data));
            }
        }
    }
    if status.get("status_str").and_then(Value::as_str) == Some("error") {
        return Some((
            "ExecutionError".to_owned(),
            "ComfyUI でエラーが発生しました。".to_owned(),
            status.to_string(),
        ));
    }
    None
}

fn is_history_interrupted(entry: &Value) -> bool {
    let status = &entry["status"];
    if status.get("status_str").and_then(Value::as_str) == Some("interrupted") {
        return true;
    }
    status
        .get("messages")
        .and_then(Value::as_array)
        .is_some_and(|messages| {
            messages
                .iter()
                .any(|item| item.get(0).and_then(Value::as_str) == Some("execution_interrupted"))
        })
}

/// Extracts ordered `ComfyAudioRef`s from a completed `/history/{prompt_id}` entry.
pub fn extract_output_audio_refs(
    entry: &Value,
    save_node_ids: &[String],
) -> Result<Vec<ComfyAudioRef>, String> {
    let outputs = &entry["outputs"];
    let mut refs = Vec::with_capacity(save_node_ids.len());
    for node_id in save_node_ids {
        let Some(first) = outputs
            .get(node_id)
            .and_then(|node| node.get("audio"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return Err(format!(
                "ComfyUI の出力ノード {node_id} に音声がありません。"
            ));
        };
        let filename = first["filename"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("ComfyUI の出力ノード {node_id} のファイル名が空です。"))?
            .to_owned();
        let subfolder = first["subfolder"].as_str().unwrap_or_default().to_owned();
        let file_type = first["type"].as_str().unwrap_or("output").to_owned();
        refs.push(ComfyAudioRef {
            filename,
            subfolder,
            file_type,
        });
    }
    Ok(refs)
}

fn resolve_history_outputs(
    entry: &Value,
    save_node_ids: &[String],
) -> Result<Vec<ComfyAudioRef>, EngineError> {
    if let Some((error_type, error, trace)) = extract_history_error(entry) {
        return Err(EngineError::Failed {
            error_type,
            error,
            trace,
        });
    }
    if is_history_interrupted(entry) {
        return Err(EngineError::Died("生成が中断されました。".to_owned()));
    }
    extract_output_audio_refs(entry, save_node_ids).map_err(|msg| EngineError::Failed {
        error_type: "OutputMissing".to_owned(),
        error: msg.clone(),
        trace: format!("{msg}\n{entry}"),
    })
}

/// Extracts structured error information from a `ComfyUI` `POST /prompt` error reply.
pub fn extract_prompt_error(body: &Value) -> (String, String, String) {
    let err_obj = &body["error"];
    let error_type = err_obj["type"].as_str().unwrap_or("PromptError").to_owned();
    let msg = err_obj["message"]
        .as_str()
        .or_else(|| body["error"].as_str())
        .unwrap_or("ComfyUI へのプロンプト送信に失敗しました。");
    let details = err_obj["details"].as_str().unwrap_or_default();
    let error = if details.is_empty() {
        msg.to_owned()
    } else {
        format!("{msg}: {details}")
    };
    (error_type, error, body.to_string())
}

/// Checks whether a `ComfyUI` `/queue` response lists `prompt_id` in running or pending queues.
pub fn queue_contains_prompt(queue: &Value, prompt_id: &str) -> bool {
    for key in ["queue_running", "queue_pending"] {
        if let Some(items) = queue.get(key).and_then(Value::as_array)
            && items
                .iter()
                .any(|item| item.get(1).and_then(Value::as_str) == Some(prompt_id))
        {
            return true;
        }
    }
    false
}

/// Pure Rust ComfyUI mock server shared by unit tests in `src/`.
#[cfg(test)]
#[path = "../tests/support/mock_comfyui.rs"]
pub(crate) mod mock_comfyui;

#[cfg(test)]
pub(crate) fn stub() -> Engine {
    use std::sync::OnceLock;

    static STUB_URL: OnceLock<String> = OnceLock::new();
    let url = STUB_URL.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("mock comfyui runtime");
            rt.block_on(async move {
                let server = mock_comfyui::MockComfyUi::start().await;
                let url = server.url().to_owned();
                let _ = tx.send(url);
                std::future::pending::<()>().await;
                drop(server);
            });
        });
        rx.recv().expect("receive mock comfyui url")
    });
    Engine::new(url)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn ws_url_converts_http_and_https() {
        assert_eq!(
            ws_url("http://127.0.0.1:8187/", "abc-123").as_deref(),
            Some("ws://127.0.0.1:8187/ws?clientId=abc-123")
        );
        assert_eq!(
            ws_url("https://example.local", "a b").as_deref(),
            Some("wss://example.local/ws?clientId=a%20b")
        );
        assert_eq!(ws_url("ftp://example.local", "x"), None);
    }

    #[test]
    fn reference_upload_name_is_deterministic_and_sanitizes_extension() {
        let a = reference_upload_name(b"AUDIO", "WAV");
        let b = reference_upload_name(b"AUDIO", ".wav");
        let c = reference_upload_name(b"OTHER", "wav");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(
            a.starts_with("vd-ref-")
                && std::path::Path::new(&a)
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("wav")),
            "{a}"
        );
        let bad = reference_upload_name(b"AUDIO", "../../sh");
        assert!(
            std::path::Path::new(&bad)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sh")),
            "{bad}"
        );
        let empty = reference_upload_name(b"AUDIO", "");
        assert!(
            std::path::Path::new(&empty)
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav")),
            "{empty}"
        );
    }

    #[test]
    fn parse_runtime_info_reads_node_schema_and_gpu_capability() {
        let obj = json!({
            "IrodoriTTSGenerate": {
                "input": {
                    "required": {
                        "device": ["COMBO", {"options": ["auto", "cuda", "cpu"]}],
                        "precision": ["COMBO", {"options": ["fp32", "bf16"]}],
                    }
                }
            }
        });
        let stats = json!({
            "devices": [
                {"type": "cuda", "name": "cuda:0 NVIDIA GeForce RTX 3060 : cudaMallocAsync"}
            ]
        });
        let mut rt = parse_runtime_info(&obj, Some(&stats)).unwrap();
        prefer_bf16(&mut rt);
        assert_eq!(rt.devices, ["cuda", "cpu"]);
        assert_eq!(rt.precisions["cuda"], ["bf16", "fp32"]);
        assert_eq!(rt.precisions["cpu"], ["fp32"]);
        assert_eq!(rt.cuda_capability, Some((8, 6)));
        assert_eq!(rt.max_candidates, 32);

        let cpu_stats = json!({"devices": [{"type": "cpu", "name": "cpu"}]});
        let cpu_rt = parse_runtime_info(&obj, Some(&cpu_stats)).unwrap();
        assert_eq!(cpu_rt.devices, ["cpu"]);
        assert_eq!(cpu_rt.cuda_capability, None);

        assert!(
            parse_runtime_info(&json!({}), None).is_err(),
            "missing node rejected"
        );
    }

    #[test]
    fn parses_history_errors_and_output_audio_refs() {
        let err_entry = json!({
            "status": {
                "status_str": "error",
                "messages": [
                    ["execution_error", {
                        "exception_type": "ValueError",
                        "exception_message": "seed must be an integer",
                        "traceback": ["Traceback: seed"]
                    }]
                ]
            }
        });
        assert_eq!(
            extract_history_error(&err_entry),
            Some((
                "ValueError".to_owned(),
                "seed must be an integer".to_owned(),
                "Traceback: seed".to_owned(),
            ))
        );

        let ok_entry = json!({
            "status": {"status_str": "success", "completed": true},
            "outputs": {
                "save_0": {"audio": [{"filename": "a.wav", "subfolder": "audio/voice-desk", "type": "output"}]},
                "save_1": {"audio": [{"filename": "b.wav", "subfolder": "audio/voice-desk", "type": "output"}]}
            }
        });
        let refs =
            extract_output_audio_refs(&ok_entry, &["save_0".to_owned(), "save_1".to_owned()])
                .unwrap();
        assert_eq!(refs.len(), 2);
        assert_eq!(refs[0].filename, "a.wav");
        assert_eq!(refs[1].filename, "b.wav");
    }

    #[test]
    fn ws_event_parsing_filters_by_prompt_id() {
        let id = "11111111-1111-4111-8111-111111111111";
        assert_eq!(
            parse_ws_event(
                &json!({"type": "executing", "data": {"node": null, "prompt_id": id}}).to_string(),
                id
            ),
            WsEvent::Finished
        );
        assert_eq!(
            parse_ws_event(
                &json!({"type": "executing", "data": {"node": "gen_0", "prompt_id": id}})
                    .to_string(),
                id
            ),
            WsEvent::Ignore
        );
        assert_eq!(
            parse_ws_event(
                &json!({"type": "execution_success", "data": {"prompt_id": "other"}}).to_string(),
                id
            ),
            WsEvent::Ignore
        );
        assert_eq!(
            parse_ws_event(
                &json!({"type": "execution_interrupted", "data": {"prompt_id": id}}).to_string(),
                id
            ),
            WsEvent::Interrupted
        );
    }

    #[tokio::test]
    async fn an_unreachable_engine_is_unavailable() {
        let engine = Engine::new("http://127.0.0.1:9/");
        assert!(
            matches!(
                engine.probe_runtime().await,
                Err(EngineError::Unavailable(_))
            ),
            "closed port should report Unavailable"
        );
    }
}
