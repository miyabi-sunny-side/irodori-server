//! Pure Rust mock `ComfyUI` HTTP/WebSocket server for unit, integration, and browser E2E tests.
#![allow(dead_code)]

use std::{
    collections::{HashMap, HashSet},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Json, Router,
    extract::{
        Multipart, Path as UrlPath, Query, State,
        ws::{Message as WsMsg, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{net::TcpListener, sync::broadcast};

/// Configuration for [`MockComfyUi`].
#[derive(Clone, Debug)]
pub struct MockComfyConfig {
    /// Whether `/ws` WebSocket endpoint is enabled (`false` mimics `comfy-router`).
    pub enable_ws: bool,
    /// Whether `/system_stats` reports an NVIDIA RTX 3060 CUDA device.
    pub has_cuda: bool,
    /// Optional fixed delay for every prompt (in addition to the `"ゆっくり"` trigger).
    pub delay: Duration,
}

impl Default for MockComfyConfig {
    fn default() -> Self {
        Self {
            enable_ws: true,
            has_cuda: true,
            delay: Duration::ZERO,
        }
    }
}

/// Recorded upload entry.
#[derive(Clone, Debug)]
pub struct UploadedFile {
    pub name: String,
    pub subfolder: String,
    pub bytes: Vec<u8>,
}

/// Shared observable state of a running [`MockComfyUi`].
pub struct MockComfyState {
    pub config: MockComfyConfig,
    pub uploads: Mutex<Vec<UploadedFile>>,
    pub prompts: Mutex<Vec<(String, Value)>>,
    pub interrupts: Mutex<Vec<Option<String>>>,
    pub free_count: AtomicUsize,
    running: Mutex<HashSet<String>>,
    interrupted_ids: Mutex<HashSet<String>>,
    history: Mutex<HashMap<String, Value>>,
    audio_files: Mutex<HashMap<String, Vec<u8>>>,
    ws_tx: broadcast::Sender<String>,
}

impl MockComfyState {
    pub fn uploads(&self) -> Vec<UploadedFile> {
        self.uploads
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn prompts(&self) -> Vec<(String, Value)> {
        self.prompts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn interrupts(&self) -> Vec<Option<String>> {
        self.interrupts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn free_count(&self) -> usize {
        self.free_count.load(Ordering::SeqCst)
    }
}

/// Running local `ComfyUI` mock server; shuts down when dropped.
pub struct MockComfyUi {
    url: String,
    state: Arc<MockComfyState>,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockComfyUi {
    pub async fn start() -> Self {
        Self::start_with_config(MockComfyConfig::default()).await
    }

    pub async fn start_with_config(config: MockComfyConfig) -> Self {
        let (ws_tx, _) = broadcast::channel(64);
        let state = Arc::new(MockComfyState {
            config,
            uploads: Mutex::new(Vec::new()),
            prompts: Mutex::new(Vec::new()),
            interrupts: Mutex::new(Vec::new()),
            free_count: AtomicUsize::new(0),
            running: Mutex::new(HashSet::new()),
            interrupted_ids: Mutex::new(HashSet::new()),
            history: Mutex::new(HashMap::new()),
            audio_files: Mutex::new(HashMap::new()),
            ws_tx,
        });

        let mut app = Router::new()
            .route("/object_info/{node}", get(handle_object_info))
            .route("/system_stats", get(handle_system_stats))
            .route("/upload/image", post(handle_upload_image))
            .route("/prompt", post(handle_prompt))
            .route("/queue", get(handle_queue_get).post(handle_queue_post))
            .route("/history/{id}", get(handle_history_by_id))
            .route("/view", get(handle_view))
            .route("/interrupt", post(handle_interrupt))
            .route("/free", post(handle_free));
        if state.config.enable_ws {
            app = app.route("/ws", get(handle_ws));
        }
        let app = app.with_state(Arc::clone(&state));

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock comfyui");
        let port = listener.local_addr().expect("mock comfyui addr").port();
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app)
                .with_graceful_shutdown(async {
                    let _ = rx.await;
                })
                .await;
        });

        Self {
            url: format!("http://127.0.0.1:{port}"),
            state,
            shutdown: Some(tx),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn state(&self) -> &Arc<MockComfyState> {
        &self.state
    }
}

impl Drop for MockComfyUi {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

/// Generates a silent 16-bit mono 8 kHz WAV of 1.2 seconds (long enough to register as a voice).
pub fn silent_wav_bytes() -> Vec<u8> {
    let rate = 8000u32;
    let frames = 9600u32;
    let data_bytes = frames * 2;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&(rate * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    out.resize(44 + data_bytes as usize, 0);
    out
}

async fn handle_object_info(UrlPath(node): UrlPath<String>) -> Response {
    if node != "IrodoriTTSGenerate" {
        return Json(json!({})).into_response();
    }
    Json(json!({
        "IrodoriTTSGenerate": {
            "input": {
                "required": {
                    "mode": ["COMBO", {
                        "default": "text",
                        "options": [
                            "text",
                            "text_caption",
                            "text_reference",
                            "text_caption_reference",
                            "text_speaker",
                            "text_caption_speaker"
                        ]
                    }],
                    "device": ["COMBO", {"default": "auto", "options": ["auto", "cuda", "cpu"]}],
                    "precision": ["COMBO", {"default": "fp32", "options": ["fp32", "bf16"]}],
                    "codec_device": ["COMBO", {"default": "cpu", "options": ["cpu", "cuda"]}]
                },
                "optional": {
                    "model_name": ["COMBO", {
                        "default": "Irodori-TTS-v4.1-Small",
                        "options": [
                            "Irodori-TTS-v4.1-Small",
                            "Irodori-TTS-v4.1-Small-MF",
                            "Irodori-TTS-v4.1-Anime",
                            "Irodori-TTS-v4-Large",
                            "Irodori-TTS-v4-Large-Quantized/int8-weight-only",
                            "Irodori-TTS-v4-Large-Quantized/int4-weight-only"
                        ]
                    }]
                }
            },
            "output": ["AUDIO"],
            "name": "IrodoriTTSGenerate"
        }
    }))
    .into_response()
}

async fn handle_system_stats(State(state): State<Arc<MockComfyState>>) -> Json<Value> {
    if state.config.has_cuda {
        Json(json!({
            "devices": [
                {
                    "index": 0,
                    "name": "cuda:0 NVIDIA GeForce RTX 3060 : cudaMallocAsync",
                    "type": "cuda",
                    "vram_free": 12_000_000_000u64,
                    "vram_total": 12_487_622_656u64
                }
            ],
            "system": { "comfyui_version": "0.47.1" }
        }))
    } else {
        Json(json!({
            "devices": [
                { "index": 0, "name": "cpu", "type": "cpu" }
            ],
            "system": { "comfyui_version": "0.47.1" }
        }))
    }
}

async fn handle_upload_image(
    State(state): State<Arc<MockComfyState>>,
    mut multipart: Multipart,
) -> Response {
    let mut name = String::new();
    let mut subfolder = String::new();
    let mut bytes = Vec::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        match field.name() {
            Some("subfolder") => {
                if let Ok(text) = field.text().await {
                    subfolder = text;
                }
            }
            Some("image") => {
                if let Some(fname) = field.file_name() {
                    name = fname.to_owned();
                }
                if let Ok(data) = field.bytes().await {
                    bytes = data.to_vec();
                }
            }
            _ => {}
        }
    }
    if name.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"error": "missing image"})),
        )
            .into_response();
    }
    state
        .uploads
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(UploadedFile {
            name: name.clone(),
            subfolder: subfolder.clone(),
            bytes,
        });
    Json(json!({
        "name": name,
        "subfolder": subfolder,
        "type": "input"
    }))
    .into_response()
}

fn is_canonical_uuid(s: &str) -> bool {
    s.len() == 36 && s == s.to_ascii_lowercase() && uuid::Uuid::parse_str(s).is_ok()
}

async fn handle_prompt(
    State(state): State<Arc<MockComfyState>>,
    Json(payload): Json<Value>,
) -> Response {
    let prompt_id = match payload.get("prompt_id").and_then(Value::as_str) {
        Some(id) if is_canonical_uuid(id) => id.to_owned(),
        Some(bad) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "error": {
                        "type": "invalid_prompt_id",
                        "message": format!("prompt_id must be a canonical UUID: {bad}")
                    }
                })),
            )
                .into_response();
        }
        None => uuid::Uuid::new_v4().to_string(),
    };
    let workflow = payload["prompt"].clone();
    state
        .prompts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push((prompt_id.clone(), workflow.clone()));

    // Enforce ComfyUI's rule that MultiCombo list values are wrapped in `{"__value__": [...]}`.
    if let Some(nodes) = workflow.as_object() {
        for (node_id, node) in nodes {
            if node["class_type"] == "IrodoriTTSLoadReferenceAudios"
                && node["inputs"]["files"].is_array()
            {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({
                        "error": {
                            "type": "prompt_outputs_failed_validation",
                            "message": "Prompt outputs failed validation"
                        },
                        "node_errors": {
                            node_id: {
                                "errors": [{
                                    "type": "bad_linked_input",
                                    "message": "Bad linked input, must be a length-2 list of [node_id, slot_index]",
                                    "details": "files"
                                }]
                            }
                        }
                    })),
                )
                    .into_response();
            }
        }
    }

    let first_text = workflow
        .as_object()
        .and_then(|map| {
            map.values().find_map(|node| {
                (node["class_type"] == "IrodoriTTSGenerate")
                    .then(|| node["inputs"]["text"].as_str())
                    .flatten()
            })
        })
        .unwrap_or_default()
        .to_owned();

    // Trigger "落ちる" simulates ComfyUI crashing / returning broken response.
    if first_text == "落ちる" {
        return (StatusCode::INTERNAL_SERVER_ERROR, "broken").into_response();
    }

    state
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(prompt_id.clone());

    let state_bg = Arc::clone(&state);
    let pid_bg = prompt_id.clone();
    tokio::spawn(async move {
        execute_mock_prompt(state_bg, pid_bg, workflow, first_text).await;
    });

    Json(json!({
        "prompt_id": prompt_id,
        "number": 1,
        "node_errors": {}
    }))
    .into_response()
}

async fn execute_mock_prompt(
    state: Arc<MockComfyState>,
    prompt_id: String,
    workflow: Value,
    first_text: String,
) {
    let wait = if first_text == "ゆっくり" {
        Duration::from_millis(400).max(state.config.delay)
    } else {
        state.config.delay
    };
    if !wait.is_zero() {
        let step = Duration::from_millis(20);
        let mut elapsed = Duration::ZERO;
        while elapsed < wait {
            if is_interrupted(&state, &prompt_id) {
                finish_interrupted(&state, &prompt_id);
                return;
            }
            tokio::time::sleep(step).await;
            elapsed += step;
        }
    }
    if is_interrupted(&state, &prompt_id) {
        finish_interrupted(&state, &prompt_id);
        return;
    }
    if first_text == "失敗" {
        finish_error(&state, &prompt_id);
    } else {
        finish_success(&state, &prompt_id, &workflow);
    }
}

fn is_interrupted(state: &MockComfyState, prompt_id: &str) -> bool {
    state
        .interrupted_ids
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(prompt_id)
}

fn finish_error(state: &MockComfyState, prompt_id: &str) {
    let entry = json!({
        "status": {
            "status_str": "error",
            "completed": false,
            "messages": [
                ["execution_error", {
                    "prompt_id": prompt_id,
                    "exception_type": "ValueError",
                    "exception_message": "seed must be an integer",
                    "traceback": ["Traceback: seed"]
                }]
            ]
        },
        "outputs": {}
    });
    state
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(prompt_id.to_owned(), entry);
    state
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(prompt_id);
    let _ = state.ws_tx.send(
        json!({
            "type": "execution_error",
            "data": {
                "prompt_id": prompt_id,
                "exception_type": "ValueError",
                "exception_message": "seed must be an integer",
                "traceback": ["Traceback: seed"]
            }
        })
        .to_string(),
    );
}

fn finish_success(state: &MockComfyState, prompt_id: &str, workflow: &Value) {
    let wav = silent_wav_bytes();
    let mut outputs = Map::new();
    if let Some(nodes) = workflow.as_object() {
        for (node_id, node) in nodes {
            if node["class_type"] == "IrodoriTTSSaveAudio" {
                let prefix = node["inputs"]["filename_prefix"]
                    .as_str()
                    .unwrap_or("irodori");
                let filename = format!("{prefix}_00001.wav");
                let dir = node["inputs"]["directory"].as_str().unwrap_or("voice-desk");
                let subfolder = if dir.is_empty() {
                    "audio".to_owned()
                } else {
                    format!("audio/{dir}")
                };
                state
                    .audio_files
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(format!("{subfolder}/{filename}"), wav.clone());
                outputs.insert(
                    node_id.clone(),
                    json!({
                        "audio": [{
                            "filename": filename,
                            "subfolder": subfolder,
                            "type": "output"
                        }]
                    }),
                );
            }
        }
    }
    let entry = json!({
        "status": {
            "status_str": "success",
            "completed": true,
            "messages": []
        },
        "outputs": Value::Object(outputs)
    });
    state
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(prompt_id.to_owned(), entry);
    state
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(prompt_id);
    let _ = state.ws_tx.send(
        json!({
            "type": "executing",
            "data": { "node": null, "prompt_id": prompt_id }
        })
        .to_string(),
    );
}

fn finish_interrupted(state: &MockComfyState, prompt_id: &str) {
    let entry = json!({
        "status": {
            "status_str": "interrupted",
            "completed": false,
            "messages": [
                ["execution_interrupted", { "prompt_id": prompt_id }]
            ]
        },
        "outputs": {}
    });
    state
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(prompt_id.to_owned(), entry);
    state
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(prompt_id);
    let _ = state.ws_tx.send(
        json!({
            "type": "execution_interrupted",
            "data": { "prompt_id": prompt_id }
        })
        .to_string(),
    );
}

async fn handle_queue_get(State(state): State<Arc<MockComfyState>>) -> Json<Value> {
    let running: Vec<Value> = state
        .running
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .map(|id| json!([1, id, {}]))
        .collect();
    Json(json!({
        "queue_running": running,
        "queue_pending": []
    }))
}

async fn handle_queue_post() -> StatusCode {
    StatusCode::OK
}

async fn handle_history_by_id(
    State(state): State<Arc<MockComfyState>>,
    UrlPath(id): UrlPath<String>,
) -> Json<Value> {
    let maybe = state
        .history
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&id)
        .cloned();
    match maybe {
        Some(entry) => Json(json!({ id: entry })),
        None => Json(json!({})),
    }
}

#[derive(Deserialize)]
struct ViewQuery {
    filename: String,
    #[serde(default)]
    subfolder: String,
}

async fn handle_view(
    State(state): State<Arc<MockComfyState>>,
    Query(query): Query<ViewQuery>,
) -> Response {
    let key = if query.subfolder.is_empty() {
        query.filename
    } else {
        format!("{}/{}", query.subfolder, query.filename)
    };
    let maybe = state
        .audio_files
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&key)
        .cloned();
    match maybe {
        Some(bytes) => ([(header::CONTENT_TYPE, "audio/wav")], bytes).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn handle_interrupt(
    State(state): State<Arc<MockComfyState>>,
    body: axum::body::Bytes,
) -> StatusCode {
    let prompt_id = serde_json::from_slice::<Value>(&body).ok().and_then(|v| {
        v.get("prompt_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    });
    state
        .interrupts
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(prompt_id.clone());
    if let Some(id) = prompt_id {
        state
            .interrupted_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id);
    } else {
        let running: Vec<String> = state
            .running
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .cloned()
            .collect();
        let mut interrupted = state
            .interrupted_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for id in running {
            interrupted.insert(id);
        }
    }
    StatusCode::OK
}

async fn handle_free(State(state): State<Arc<MockComfyState>>) -> Json<Value> {
    state.free_count.fetch_add(1, Ordering::SeqCst);
    Json(json!({"ok": true}))
}

async fn handle_ws(State(state): State<Arc<MockComfyState>>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| serve_ws(socket, state))
}

async fn serve_ws(mut socket: WebSocket, state: Arc<MockComfyState>) {
    let mut rx = state.ws_tx.subscribe();
    while let Ok(msg) = rx.recv().await {
        if socket.send(WsMsg::Text(msg.into())).await.is_err() {
            break;
        }
    }
}
