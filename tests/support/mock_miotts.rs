//! Pure Rust mock `MioTTS` HTTP server for integration and browser E2E tests.
#![allow(dead_code)]

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

use axum::{
    Json, Router,
    extract::{Multipart, Path as UrlPath, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use tokio::net::TcpListener;

struct MioState {
    builtin: Vec<String>,
    custom: Mutex<Vec<String>>,
    unloaded: AtomicUsize,
    wav_b64: String,
}

/// Running local `MioTTS` mock server; shuts down when dropped.
pub struct MockMioTts {
    url: String,
    shutdown: Option<tokio::sync::oneshot::Sender<()>>,
}

impl MockMioTts {
    pub async fn start() -> Self {
        let wav_b64 = BASE64.encode(silent_wav_16k());
        let state = Arc::new(MioState {
            builtin: vec!["jp_female".to_owned(), "jp_male".to_owned()],
            custom: Mutex::new(Vec::new()),
            unloaded: AtomicUsize::new(0),
            wav_b64,
        });

        let app = Router::new()
            .route("/health", get(handle_health))
            .route("/v1/models", get(handle_models))
            .route(
                "/v1/presets",
                get(handle_list_presets).post(handle_save_preset),
            )
            .route("/v1/presets/{preset_id}", delete(handle_delete_preset))
            .route("/v1/tts", post(handle_tts))
            .route("/unload", post(handle_unload))
            .with_state(state);

        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock mio-tts");
        let port = listener.local_addr().expect("mock mio-tts addr").port();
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
            shutdown: Some(tx),
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for MockMioTts {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}

fn silent_wav_16k() -> Vec<u8> {
    let rate = 16000u32;
    let frames = 19200u32; // 1.2s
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

async fn handle_health() -> Json<Value> {
    Json(json!({
        "status": "ok",
        "codec_loaded": false,
        "default_model": "MioTTS-1.2B-Q8_0.gguf",
        "models_count": 3
    }))
}

async fn handle_models() -> Json<Value> {
    Json(json!({
        "default_model": "MioTTS-1.2B-Q8_0.gguf",
        "models": [
            {"id": "MioTTS-0.4B-Q8_0.gguf", "label": "0.4B (Fast)", "default": false},
            {"id": "MioTTS-1.2B-Q8_0.gguf", "label": "1.2B (Balanced)", "default": true},
            {"id": "MioTTS-2.6B-Q8_0.gguf", "label": "2.6B (Quality)", "default": false}
        ]
    }))
}

async fn handle_list_presets(State(state): State<Arc<MioState>>) -> Json<Value> {
    let custom = state
        .custom
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let mut presets = state.builtin.clone();
    presets.extend(custom.iter().cloned());
    Json(json!({
        "presets": presets,
        "builtin": state.builtin,
        "custom": custom
    }))
}

async fn handle_save_preset(
    State(state): State<Arc<MioState>>,
    mut multipart: Multipart,
) -> Response {
    let mut preset_id = String::new();
    while let Ok(Some(field)) = multipart.next_field().await {
        if field.name() == Some("preset_id")
            && let Ok(text) = field.text().await
        {
            text.trim().clone_into(&mut preset_id);
        }
    }
    if preset_id.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({"detail": "missing preset_id"})),
        )
            .into_response();
    }
    let custom = {
        let mut guard = state
            .custom
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !guard.contains(&preset_id) && !state.builtin.contains(&preset_id) {
            guard.push(preset_id.clone());
        }
        guard.clone()
    };
    let mut presets = state.builtin.clone();
    presets.extend(custom.iter().cloned());
    Json(json!({
        "preset_id": preset_id,
        "presets": presets,
        "builtin": state.builtin,
        "custom": custom
    }))
    .into_response()
}

async fn handle_delete_preset(
    State(state): State<Arc<MioState>>,
    UrlPath(preset_id): UrlPath<String>,
) -> Response {
    let preset_id = preset_id.trim().to_owned();
    if state.builtin.contains(&preset_id) {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({"detail": "cannot delete builtin"})),
        )
            .into_response();
    }
    let custom = {
        let mut guard = state
            .custom
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(pos) = guard.iter().position(|p| p == &preset_id) else {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": "preset not found"})),
            )
                .into_response();
        };
        guard.remove(pos);
        guard.clone()
    };
    let mut presets = state.builtin.clone();
    presets.extend(custom.iter().cloned());
    Json(json!({
        "deleted": preset_id,
        "presets": presets,
        "builtin": state.builtin,
        "custom": custom
    }))
    .into_response()
}

async fn handle_tts(State(state): State<Arc<MioState>>, Json(req): Json<Value>) -> Response {
    let model = req["llm"]["model"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("MioTTS-1.2B-Q8_0.gguf")
        .to_owned();
    if req["reference"]["type"] == "base64" {
        let decoded = BASE64
            .decode(req["reference"]["data"].as_str().unwrap_or_default())
            .unwrap_or_default();
        if decoded.is_empty() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({"detail": "empty reference"})),
            )
                .into_response();
        }
    }
    Json(json!({
        "audio": state.wav_b64,
        "format": "base64",
        "model": model,
        "sample_rate": 16000,
        "audio_sec": 1.2,
        "rtf": 0.25,
        "token_count": 42,
        "normalized_text": req["text"].as_str().unwrap_or_default(),
        "timings": { "llm_sec": 0.2, "parse_sec": 0.01, "codec_sec": 0.09, "total_sec": 0.3 }
    }))
    .into_response()
}

async fn handle_unload(State(state): State<Arc<MioState>>) -> Json<Value> {
    state.unloaded.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "ok": true,
        "unloaded_models": ["MioTTS-1.2B-Q8_0.gguf"]
    }))
}
