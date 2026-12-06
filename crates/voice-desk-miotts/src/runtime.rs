//! Supervisor runtime coordinating LLM calls, GPU leases, worker reuse, and idle unload.

use std::{
    sync::{Arc, Mutex as StdMutex},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use tokio::{sync::Mutex as AsyncMutex, task::JoinHandle};
use tracing::{error, info, warn};

use crate::{
    audio::{self, AudioError, CODEC_SAMPLE_RATE},
    config::SupervisorConfig,
    lease::{LeaseGuard, RouterLeaseClient},
    llm::{ChatSampling, LlmClient},
    models::{self, ModelDescriptor},
    presets::{self, PresetError, PresetListing},
    text,
    worker::{WorkerError, WorkerManager},
};

#[derive(Clone, Debug, Default, Deserialize)]
pub struct LlmRequestParams {
    pub model: Option<String>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: Option<u32>,
    pub repetition_penalty: Option<f64>,
    pub presence_penalty: Option<f64>,
    pub frequency_penalty: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ReferenceParam {
    #[serde(rename = "type")]
    pub kind: String,
    pub data: Option<String>,
    pub preset_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct OutputParam {
    pub format: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TtsRequest {
    pub text: String,
    pub reference: Option<ReferenceParam>,
    pub llm: Option<LlmRequestParams>,
    pub output: Option<OutputParam>,
}

#[derive(Clone, Debug, Serialize)]
pub struct TtsTimings {
    pub llm_sec: f64,
    pub parse_sec: f64,
    pub codec_sec: f64,
    pub total_sec: f64,
}

#[derive(Clone, Debug)]
pub struct TtsOutput {
    pub wav_bytes: Vec<u8>,
    pub format: String,
    pub model: String,
    pub sample_rate: u32,
    pub audio_sec: f64,
    pub rtf: f64,
    pub token_count: usize,
    pub normalized_text: String,
    pub timings: TtsTimings,
}

#[derive(Clone, Debug, Serialize)]
pub struct HealthInfo {
    pub status: &'static str,
    pub codec_loaded: bool,
    pub default_model: Option<String>,
    pub models_count: usize,
}

#[derive(Debug)]
pub struct RuntimeError {
    pub status: axum::http::StatusCode,
    pub detail: String,
}

impl RuntimeError {
    pub fn bad_request(detail: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::BAD_REQUEST,
            detail: detail.into(),
        }
    }

    pub fn forbidden(detail: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::FORBIDDEN,
            detail: detail.into(),
        }
    }

    pub fn not_found(detail: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::NOT_FOUND,
            detail: detail.into(),
        }
    }

    pub fn unprocessable(detail: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            detail: detail.into(),
        }
    }

    pub fn bad_gateway(detail: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::BAD_GATEWAY,
            detail: detail.into(),
        }
    }

    pub fn unavailable(detail: impl Into<String>) -> Self {
        Self {
            status: axum::http::StatusCode::SERVICE_UNAVAILABLE,
            detail: detail.into(),
        }
    }
}

impl From<PresetError> for RuntimeError {
    fn from(err: PresetError) -> Self {
        match err {
            PresetError::InvalidId(msg) | PresetError::InvalidEmbedding(msg) => {
                Self::bad_request(msg)
            }
            PresetError::BuiltinProtected(msg) => Self::forbidden(msg),
            PresetError::NotFound(msg) => Self::not_found(msg),
            PresetError::Io(msg) => Self::bad_gateway(msg),
        }
    }
}

impl From<AudioError> for RuntimeError {
    fn from(err: AudioError) -> Self {
        match err {
            AudioError::BadInput(msg) | AudioError::Decode(msg) => Self::bad_request(msg),
        }
    }
}

struct IdleState {
    seq: u64,
    handle: Option<JoinHandle<()>>,
}

#[derive(Clone)]
pub struct MioSupervisor {
    inner: Arc<SupervisorInner>,
}

struct SupervisorInner {
    config: SupervisorConfig,
    llm: LlmClient,
    lease: Option<RouterLeaseClient>,
    work_lock: AsyncMutex<()>,
    worker: AsyncMutex<WorkerManager>,
    idle: StdMutex<IdleState>,
}

fn round4(v: f64) -> f64 {
    (v * 10_000.0).round() / 10_000.0
}

fn map_worker_error(err: WorkerError) -> RuntimeError {
    match err {
        WorkerError::BadInput(msg) => RuntimeError::bad_request(msg),
        WorkerError::Oom(_) => {
            RuntimeError::unavailable("GPU メモリが不足しました。解放したので再試行してください。")
        }
        WorkerError::Crashed(msg) | WorkerError::Failed(msg) => {
            RuntimeError::bad_gateway(format!("MioCodec 推論に失敗しました: {msg}"))
        }
    }
}

enum ResolvedReference {
    Preset(String),
    RawAudio(Vec<u8>),
}

impl MioSupervisor {
    pub fn new(config: SupervisorConfig) -> Self {
        let llm = LlmClient::new(
            &config.llm_base_url,
            config.llm_api_key.clone(),
            config.llm_timeout_secs,
        );
        let lease = config.lease.clone().map(RouterLeaseClient::new);
        let worker = WorkerManager::new(
            config.worker_bin.clone(),
            config.worker_args.clone(),
            config.codec_model.clone(),
        );
        Self::with_components(config, llm, lease, worker)
    }

    pub fn with_components(
        config: SupervisorConfig,
        llm: LlmClient,
        lease: Option<RouterLeaseClient>,
        worker: WorkerManager,
    ) -> Self {
        Self {
            inner: Arc::new(SupervisorInner {
                config,
                llm,
                lease,
                work_lock: AsyncMutex::new(()),
                worker: AsyncMutex::new(worker),
                idle: StdMutex::new(IdleState {
                    seq: 0,
                    handle: None,
                }),
            }),
        }
    }

    pub fn config(&self) -> &SupervisorConfig {
        &self.inner.config
    }

    pub async fn codec_loaded(&self) -> bool {
        self.inner.worker.lock().await.is_alive()
    }

    pub async fn worker_last_pid(&self) -> Option<u32> {
        self.inner.worker.lock().await.last_pid()
    }

    pub async fn worker_spawn_count(&self) -> u64 {
        self.inner.worker.lock().await.spawn_count()
    }

    fn cancel_idle(&self) {
        let mut guard = self
            .inner
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.seq = guard.seq.wrapping_add(1);
        if let Some(handle) = guard.handle.take() {
            handle.abort();
        }
    }

    fn schedule_idle(&self) {
        let Some(secs) = self.inner.config.idle_unload_seconds else {
            return;
        };
        if secs <= 0.0 {
            return;
        }
        let delay = Duration::from_secs_f64(secs);
        let mut guard = self
            .inner
            .idle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.seq = guard.seq.wrapping_add(1);
        let target_seq = guard.seq;
        if let Some(prev) = guard.handle.take() {
            prev.abort();
        }
        let supervisor = self.clone();
        guard.handle = Some(tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _work = supervisor.inner.work_lock.lock().await;
            let still_current = {
                let mut st = supervisor
                    .inner
                    .idle
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if st.seq == target_seq {
                    st.handle = None;
                    true
                } else {
                    false
                }
            };
            if still_current {
                info!(
                    delay_secs = secs,
                    "idle timeout reached; unloading worker and LLM"
                );
                supervisor.unload_locked().await;
            }
        }));
    }

    async fn unload_locked(&self) -> Vec<String> {
        self.inner.worker.lock().await.stop().await;
        self.inner.llm.unload_models().await
    }

    pub async fn unload_all(&self) -> Vec<String> {
        self.cancel_idle();
        let _work = self.inner.work_lock.lock().await;
        self.unload_locked().await
    }

    pub async fn shutdown(&self) {
        self.cancel_idle();
        let _work = self.inner.work_lock.lock().await;
        self.inner.worker.lock().await.stop().await;
    }

    pub async fn list_models(&self) -> (Vec<ModelDescriptor>, Option<String>) {
        let ids: Vec<String> = match self.inner.llm.fetch_models().await {
            Ok(items) => items.into_iter().map(|m| m.id).collect(),
            Err(err) => {
                warn!(%err, "failed to list LLM models");
                Vec::new()
            }
        };
        let entries = models::describe_models(&ids, Some(&self.inner.config.default_model));
        let default_model = entries.iter().find(|e| e.default).map(|e| e.id.clone());
        (entries, default_model)
    }

    pub async fn health(&self) -> HealthInfo {
        let (models, default_model) = self.list_models().await;
        HealthInfo {
            status: "ok",
            codec_loaded: self.codec_loaded().await,
            default_model,
            models_count: models.len(),
        }
    }

    pub fn list_presets(&self) -> PresetListing {
        presets::list_presets(&self.inner.config.presets_dir)
    }

    async fn resolve_model(&self, requested: Option<&str>) -> Result<String, RuntimeError> {
        let (entries, default_model) = self.list_models().await;
        let ids: Vec<String> = entries.into_iter().map(|e| e.id).collect();
        if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some(picked) = models::pick_default_model(&ids, Some(req)) {
                return Ok(picked);
            }
            return Ok(req.to_owned());
        }
        default_model.ok_or_else(|| {
            RuntimeError::unavailable("LLM モデルを取得できません: no MioTTS GGUF models available")
        })
    }

    async fn acquire_lease(&self) -> Result<Option<LeaseGuard>, RuntimeError> {
        let Some(client) = &self.inner.lease else {
            return Ok(None);
        };
        client
            .acquire()
            .await
            .map(Some)
            .map_err(RuntimeError::unavailable)
    }

    fn resolve_reference(
        &self,
        reference: Option<&ReferenceParam>,
        reference_override: Option<Vec<u8>>,
    ) -> Result<ResolvedReference, RuntimeError> {
        if let Some(raw) = reference_override {
            return Ok(ResolvedReference::RawAudio(raw));
        }
        if let Some(ref_cfg) = reference {
            match ref_cfg.kind.as_str() {
                "preset" => {
                    let raw_id = ref_cfg
                        .preset_id
                        .as_deref()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or_else(|| {
                            RuntimeError::bad_request("プリセットを選択してください。")
                        })?;
                    let cleaned = presets::validate_preset_id(raw_id)?;
                    return Ok(ResolvedReference::Preset(cleaned));
                }
                "base64" => {
                    let encoded = ref_cfg
                        .data
                        .as_deref()
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| RuntimeError::bad_request("参照音声が空です。"))?;
                    let decoded = BASE64.decode(encoded).map_err(|e| {
                        RuntimeError::bad_request(format!("参照音声の base64 が不正です: {e}"))
                    })?;
                    return Ok(ResolvedReference::RawAudio(decoded));
                }
                other => {
                    return Err(RuntimeError::bad_request(format!(
                        "未対応の参照タイプです: {other}"
                    )));
                }
            }
        }
        let listing = self.list_presets();
        let fallback = if listing.presets.iter().any(|p| p == "jp_female") {
            Some("jp_female".to_owned())
        } else {
            listing.presets.into_iter().next()
        };
        fallback.map(ResolvedReference::Preset).ok_or_else(|| {
            RuntimeError::bad_request("参照音声またはプリセットを指定してください。")
        })
    }

    fn build_sampling(&self, req: Option<&LlmRequestParams>) -> ChatSampling {
        let d = &self.inner.config.llm_defaults;
        ChatSampling {
            temperature: req.and_then(|p| p.temperature).unwrap_or(d.temperature),
            top_p: req.and_then(|p| p.top_p).unwrap_or(d.top_p),
            max_tokens: req.and_then(|p| p.max_tokens).unwrap_or(d.max_tokens),
            repetition_penalty: req
                .and_then(|p| p.repetition_penalty)
                .unwrap_or(d.repetition_penalty),
            presence_penalty: req
                .and_then(|p| p.presence_penalty)
                .unwrap_or(d.presence_penalty),
            frequency_penalty: req
                .and_then(|p| p.frequency_penalty)
                .unwrap_or(d.frequency_penalty),
        }
    }

    pub async fn synthesize(
        &self,
        request: TtsRequest,
        output_format: &str,
        reference_override: Option<Vec<u8>>,
        extension_hint: Option<&str>,
    ) -> Result<TtsOutput, RuntimeError> {
        let trimmed = request.text.trim();
        if trimmed.is_empty() {
            return Err(RuntimeError::bad_request("テキストを入力してください。"));
        }
        if trimmed.chars().count() > self.inner.config.max_text_length {
            return Err(RuntimeError::bad_request(format!(
                "テキストが長すぎます（上限 {} 文字）。",
                self.inner.config.max_text_length
            )));
        }

        let (_, normalized) = text::preprocess_for_llm(trimmed);
        let sampling = self.build_sampling(request.llm.as_ref());
        let resolved_ref =
            self.resolve_reference(request.reference.as_ref(), reference_override)?;

        let max_ref_bytes = self
            .inner
            .config
            .max_reference_mb
            .saturating_mul(1024 * 1024);
        let (preset_embedding, ref_waveform) = match resolved_ref {
            ResolvedReference::Preset(preset_id) => {
                let emb =
                    presets::load_preset_embedding(&self.inner.config.presets_dir, &preset_id)?;
                (Some(emb), None)
            }
            ResolvedReference::RawAudio(raw) => {
                if raw.len() > max_ref_bytes {
                    return Err(RuntimeError::bad_request(format!(
                        "参照音声が大きすぎます（上限 {} MB）。",
                        self.inner.config.max_reference_mb
                    )));
                }
                let waveform = audio::decode_reference_waveform(
                    &raw,
                    extension_hint,
                    CODEC_SAMPLE_RATE,
                    self.inner.config.max_reference_seconds,
                )
                .await?;
                (None, Some(waveform))
            }
        };

        let _work = self.inner.work_lock.lock().await;
        self.cancel_idle();

        let model_id = self
            .resolve_model(request.llm.as_ref().and_then(|p| p.model.as_deref()))
            .await?;
        let lease = self.acquire_lease().await?;
        let mut freed_on_release = false;

        let result = self
            .synthesize_under_lease(
                &model_id,
                &normalized,
                &sampling,
                preset_embedding,
                ref_waveform,
                output_format,
                &mut freed_on_release,
            )
            .await;

        if self.inner.config.idle_unload_seconds == Some(0.0) && !freed_on_release {
            self.unload_locked().await;
            freed_on_release = true;
        }
        if let Some(guard) = lease {
            guard.release(freed_on_release).await;
        }
        if !freed_on_release {
            self.schedule_idle();
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn synthesize_under_lease(
        &self,
        model_id: &str,
        normalized: &str,
        sampling: &ChatSampling,
        preset_embedding: Option<Vec<f32>>,
        ref_waveform: Option<Vec<f32>>,
        output_format: &str,
        freed_on_release: &mut bool,
    ) -> Result<TtsOutput, RuntimeError> {
        let t_total_start = Instant::now();
        let llm_text = self
            .inner
            .llm
            .chat(model_id, normalized, sampling)
            .await
            .map_err(|err| {
                error!(%err, "LLM generation failed");
                RuntimeError::bad_gateway(format!("LLM 推論に失敗しました: {err}"))
            })?;
        let t_llm_end = Instant::now();

        let tokens = text::parse_speech_tokens(&llm_text).map_err(|_| {
            RuntimeError::unprocessable(
                "音声トークンを生成できませんでした。文言やモデルを変えて再試行してください。",
            )
        })?;
        let t_parse_end = Instant::now();

        let token_count = tokens.len();
        let decode_result = {
            let mut worker = self.inner.worker.lock().await;
            let ref_arg = ref_waveform.as_deref().map(|w| (w, CODEC_SAMPLE_RATE));
            worker.decode(tokens, preset_embedding, ref_arg).await
        };
        let (pcm, sample_rate) = match decode_result {
            Ok(ok) => ok,
            Err(WorkerError::Oom(msg)) => {
                warn!(%msg, "worker OOM; unloading LLM models and marking lease freed");
                self.inner.llm.unload_models().await;
                *freed_on_release = true;
                return Err(map_worker_error(WorkerError::Oom(msg)));
            }
            Err(err) => return Err(map_worker_error(err)),
        };
        let wav_bytes = audio::encode_wav_pcm16(&pcm, sample_rate);
        let t_codec_end = Instant::now();

        #[allow(clippy::cast_precision_loss)]
        let audio_sec = if sample_rate > 0 {
            (pcm.len() as f64) / f64::from(sample_rate)
        } else {
            0.0
        };
        let llm_sec = (t_llm_end - t_total_start).as_secs_f64();
        let parse_sec = (t_parse_end - t_llm_end).as_secs_f64();
        let codec_sec = (t_codec_end - t_parse_end).as_secs_f64();
        let total_sec = (t_codec_end - t_total_start).as_secs_f64();
        let rtf = if audio_sec > 0.0 {
            total_sec / audio_sec
        } else {
            0.0
        };

        Ok(TtsOutput {
            wav_bytes,
            format: output_format.to_owned(),
            model: model_id.to_owned(),
            sample_rate,
            audio_sec: round4(audio_sec),
            rtf: round4(rtf),
            token_count,
            normalized_text: normalized.to_owned(),
            timings: TtsTimings {
                llm_sec: round4(llm_sec),
                parse_sec: round4(parse_sec),
                codec_sec: round4(codec_sec),
                total_sec: round4(total_sec),
            },
        })
    }

    pub async fn save_preset(
        &self,
        preset_id: &str,
        filename: Option<&str>,
        audio_bytes: &[u8],
    ) -> Result<(String, PresetListing), RuntimeError> {
        let cleaned = presets::validate_preset_id(preset_id)?;
        if presets::is_builtin(&cleaned) {
            return Err(RuntimeError::forbidden(format!(
                "既定プリセット {cleaned} は上書きできません。"
            )));
        }
        audio::validate_upload_extension(filename)?;
        if audio_bytes.is_empty() {
            return Err(RuntimeError::bad_request("音声ファイルが空です。"));
        }
        let max_bytes = self
            .inner
            .config
            .max_reference_mb
            .saturating_mul(1024 * 1024);
        if audio_bytes.len() > max_bytes {
            return Err(RuntimeError::bad_request(format!(
                "参照音声が大きすぎます（上限 {} MB）。",
                self.inner.config.max_reference_mb
            )));
        }
        let ext_hint = filename
            .and_then(|f| std::path::Path::new(f).extension())
            .and_then(|e| e.to_str());
        let waveform = audio::decode_reference_waveform(
            audio_bytes,
            ext_hint,
            CODEC_SAMPLE_RATE,
            self.inner.config.max_reference_seconds,
        )
        .await?;

        let _work = self.inner.work_lock.lock().await;
        self.cancel_idle();
        let lease = self.acquire_lease().await?;
        let mut freed_on_release = false;

        let encoded = {
            let mut worker = self.inner.worker.lock().await;
            worker.encode_speaker(&waveform, CODEC_SAMPLE_RATE).await
        };
        let embedding = match encoded {
            Ok(emb) => emb,
            Err(WorkerError::Oom(msg)) => {
                self.inner.llm.unload_models().await;
                if let Some(guard) = lease {
                    guard.release(true).await;
                }
                return Err(map_worker_error(WorkerError::Oom(msg)));
            }
            Err(err) => {
                if let Some(guard) = lease {
                    guard.release(false).await;
                }
                self.schedule_idle();
                return Err(map_worker_error(err));
            }
        };

        let save_res =
            presets::save_custom_preset(&self.inner.config.presets_dir, &cleaned, &embedding);
        if self.inner.config.idle_unload_seconds == Some(0.0) {
            self.unload_locked().await;
            freed_on_release = true;
        }
        if let Some(guard) = lease {
            guard.release(freed_on_release).await;
        }
        if !freed_on_release {
            self.schedule_idle();
        }
        save_res?;
        Ok((cleaned, self.list_presets()))
    }

    pub async fn delete_preset(
        &self,
        preset_id: &str,
    ) -> Result<(String, PresetListing), RuntimeError> {
        let _work = self.inner.work_lock.lock().await;
        let cleaned = presets::validate_preset_id(preset_id)?;
        presets::delete_preset(&self.inner.config.presets_dir, &cleaned)?;
        Ok((cleaned, self.list_presets()))
    }
}
