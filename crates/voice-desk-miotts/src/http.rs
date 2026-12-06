//! HTTP API router for `voice-desk-miotts` compatible with `voice-desk`'s `MioTtsBackend`.

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Multipart, Path as UrlPath, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde_json::{Value, json};
use tower_http::trace::TraceLayer;

use crate::{
    audio,
    runtime::{
        LlmRequestParams, MioSupervisor, OutputParam, ReferenceParam, RuntimeError, TtsOutput,
        TtsRequest,
    },
};

impl IntoResponse for RuntimeError {
    fn into_response(self) -> Response {
        (self.status, Json(json!({ "detail": self.detail }))).into_response()
    }
}

pub fn app(supervisor: MioSupervisor) -> Router {
    let max_body = supervisor
        .config()
        .max_reference_mb
        .saturating_add(2)
        .saturating_mul(1024 * 1024);

    Router::new()
        .route("/health", get(handle_health))
        .route("/v1/models", get(handle_models))
        .route(
            "/v1/presets",
            get(handle_list_presets)
                .post(handle_create_preset)
                .layer(DefaultBodyLimit::max(max_body)),
        )
        .route("/v1/presets/{preset_id}", delete(handle_delete_preset))
        .route(
            "/v1/tts",
            post(handle_tts_json).layer(DefaultBodyLimit::max(max_body * 2)),
        )
        .route(
            "/v1/tts/file",
            post(handle_tts_file).layer(DefaultBodyLimit::max(max_body)),
        )
        .route("/unload", post(handle_unload))
        .route("/free", post(handle_unload))
        .with_state(supervisor)
        .layer(TraceLayer::new_for_http())
}

async fn handle_health(State(sup): State<MioSupervisor>) -> Json<Value> {
    let info = sup.health().await;
    Json(serde_json::to_value(info).unwrap_or_else(|_| json!({"status": "ok"})))
}

async fn handle_models(State(sup): State<MioSupervisor>) -> Json<Value> {
    let (models, default_model) = sup.list_models().await;
    Json(json!({
        "models": models,
        "default_model": default_model,
    }))
}

async fn handle_list_presets(State(sup): State<MioSupervisor>) -> Json<Value> {
    let listing = sup.list_presets();
    Json(serde_json::to_value(listing).unwrap_or_else(|_| json!({})))
}

async fn handle_create_preset(
    State(sup): State<MioSupervisor>,
    mut multipart: Multipart,
) -> Result<Json<Value>, RuntimeError> {
    let mut preset_id: Option<String> = None;
    let mut filename: Option<String> = None;
    let mut file_bytes: Option<Vec<u8>> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| RuntimeError::bad_request(format!("multipart 読み取りエラー: {e}")))?
    {
        match field.name() {
            Some("preset_id") => {
                let text = field.text().await.map_err(|e| {
                    RuntimeError::bad_request(format!("preset_id 読み取りエラー: {e}"))
                })?;
                preset_id = Some(text);
            }
            Some("file") => {
                filename = field.file_name().map(str::to_owned);
                let data = field.bytes().await.map_err(|e| {
                    RuntimeError::bad_request(format!("音声データ読み取りエラー: {e}"))
                })?;
                file_bytes = Some(data.to_vec());
            }
            _ => {}
        }
    }

    let id = preset_id.ok_or_else(|| RuntimeError::bad_request("preset_id が必要です。"))?;
    let bytes = file_bytes.ok_or_else(|| RuntimeError::bad_request("音声ファイルが必要です。"))?;
    let (cleaned, listing) = sup.save_preset(&id, filename.as_deref(), &bytes).await?;
    Ok(Json(json!({
        "preset_id": cleaned,
        "presets": listing.presets,
        "builtin": listing.builtin,
        "custom": listing.custom,
    })))
}

async fn handle_delete_preset(
    State(sup): State<MioSupervisor>,
    UrlPath(preset_id): UrlPath<String>,
) -> Result<Json<Value>, RuntimeError> {
    let (deleted, listing) = sup.delete_preset(&preset_id).await?;
    Ok(Json(json!({
        "deleted": deleted,
        "presets": listing.presets,
        "builtin": listing.builtin,
        "custom": listing.custom,
    })))
}

fn tts_output_response(out: TtsOutput) -> Response {
    if out.format == "wav" {
        let mut resp = ([(header::CONTENT_TYPE, "audio/wav")], out.wav_bytes).into_response();
        let headers = resp.headers_mut();
        for (name, val) in [
            ("x-miotts-model", out.model),
            ("x-miotts-sample-rate", out.sample_rate.to_string()),
            ("x-miotts-audio-sec", format!("{:.3}", out.audio_sec)),
            (
                "x-miotts-total-sec",
                format!("{:.3}", out.timings.total_sec),
            ),
            ("x-miotts-llm-sec", format!("{:.3}", out.timings.llm_sec)),
            (
                "x-miotts-codec-sec",
                format!("{:.3}", out.timings.codec_sec),
            ),
            ("x-miotts-rtf", format!("{:.4}", out.rtf)),
        ] {
            if let Ok(hv) = header::HeaderValue::from_str(&val) {
                headers.insert(name, hv);
            }
        }
        return resp;
    }

    (
        StatusCode::OK,
        Json(json!({
            "audio": BASE64.encode(out.wav_bytes),
            "format": "base64",
            "model": out.model,
            "sample_rate": out.sample_rate,
            "audio_sec": out.audio_sec,
            "rtf": out.rtf,
            "token_count": out.token_count,
            "normalized_text": out.normalized_text,
            "timings": out.timings,
        })),
    )
        .into_response()
}

async fn handle_tts_json(
    State(sup): State<MioSupervisor>,
    Json(req): Json<TtsRequest>,
) -> Result<Response, RuntimeError> {
    let fmt = req
        .output
        .as_ref()
        .and_then(|o| o.format.as_deref())
        .unwrap_or("base64")
        .to_owned();
    let out = sup.synthesize(req, &fmt, None, None).await?;
    Ok(tts_output_response(out))
}

async fn handle_tts_file(
    State(sup): State<MioSupervisor>,
    mut multipart: Multipart,
) -> Result<Response, RuntimeError> {
    let mut text = String::new();
    let mut ref_bytes: Option<Vec<u8>> = None;
    let mut ref_filename: Option<String> = None;
    let mut preset_id: Option<String> = None;
    let mut llm = LlmRequestParams::default();
    let mut output_format = "wav".to_owned();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| RuntimeError::bad_request(format!("multipart 読み取りエラー: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_owned();
        if name == "reference_audio" {
            ref_filename = field.file_name().map(str::to_owned);
            audio::validate_upload_extension(ref_filename.as_deref())?;
            let bytes = field
                .bytes()
                .await
                .map_err(|e| RuntimeError::bad_request(format!("参照音声の読み取りエラー: {e}")))?;
            if bytes.is_empty() {
                return Err(RuntimeError::bad_request("参照音声が空です。"));
            }
            ref_bytes = Some(bytes.to_vec());
            continue;
        }
        let val = field
            .text()
            .await
            .map_err(|e| RuntimeError::bad_request(format!("{name} 読み取りエラー: {e}")))?;
        let trimmed = val.trim();
        match name.as_str() {
            "text" => text = val,
            "reference_preset_id" if !trimmed.is_empty() => preset_id = Some(trimmed.to_owned()),
            "model" if !trimmed.is_empty() => llm.model = Some(trimmed.to_owned()),
            "temperature" if !trimmed.is_empty() => llm.temperature = trimmed.parse().ok(),
            "top_p" if !trimmed.is_empty() => llm.top_p = trimmed.parse().ok(),
            "max_tokens" if !trimmed.is_empty() => llm.max_tokens = trimmed.parse().ok(),
            "repetition_penalty" if !trimmed.is_empty() => {
                llm.repetition_penalty = trimmed.parse().ok();
            }
            "presence_penalty" if !trimmed.is_empty() => {
                llm.presence_penalty = trimmed.parse().ok();
            }
            "frequency_penalty" if !trimmed.is_empty() => {
                llm.frequency_penalty = trimmed.parse().ok();
            }
            "output_format" if !trimmed.is_empty() => output_format = trimmed.to_owned(),
            _ => {}
        }
    }

    let reference = if ref_bytes.is_some() {
        Some(ReferenceParam {
            kind: "base64".to_owned(),
            data: Some(String::new()),
            preset_id: None,
        })
    } else {
        preset_id.map(|id| ReferenceParam {
            kind: "preset".to_owned(),
            data: None,
            preset_id: Some(id),
        })
    };

    let ext_hint = ref_filename
        .as_deref()
        .and_then(|f| std::path::Path::new(f).extension())
        .and_then(|e| e.to_str());

    let req = TtsRequest {
        text,
        reference,
        llm: Some(llm),
        output: Some(OutputParam {
            format: Some(output_format.clone()),
        }),
    };
    let out = sup
        .synthesize(req, &output_format, ref_bytes, ext_hint)
        .await?;
    Ok(tts_output_response(out))
}

async fn handle_unload(State(sup): State<MioSupervisor>) -> Json<Value> {
    let unloaded = sup.unload_all().await;
    Json(json!({
        "ok": true,
        "unloaded_models": unloaded,
    }))
}
