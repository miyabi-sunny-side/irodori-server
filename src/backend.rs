//! Multi-TTS backend abstraction and `MioTTS` HTTP client.
//!
//! New TTS engines (such as Drama 3) implement [`TtsBackend`] and register in [`BackendRegistry`].

use std::{
    collections::BTreeMap, future::Future, path::PathBuf, pin::Pin, sync::Arc, time::Duration,
};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    engine::{Engine, EngineError},
    generation::{GenerateRequest, MODELS},
};

pub const ENGINE_IRODORI: &str = "irodori";
pub const ENGINE_MIO_TTS: &str = "mio-tts";

pub type EngineCapabilities = BTreeMap<String, bool>;

fn capabilities(entries: &[(&str, bool)]) -> EngineCapabilities {
    entries.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect()
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ModelInfo {
    pub id: String,
    pub label: String,
    pub engine: String,
    pub default: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct EngineStatus {
    pub id: String,
    pub label: String,
    pub available: bool,
    pub models: Vec<ModelInfo>,
    pub default_model: Option<String>,
    pub capabilities: EngineCapabilities,
    pub presets: Vec<String>,
    pub builtin_presets: Vec<String>,
    pub custom_presets: Vec<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct MioLlmParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repetition_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presence_penalty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frequency_penalty: Option<f64>,
}

#[derive(Clone, Debug)]
pub struct SynthRequest {
    pub text_applied: String,
    pub references: Vec<PathBuf>,
    pub irodori: GenerateRequest,
    pub preset_id: Option<String>,
    pub llm: MioLlmParams,
}

#[derive(Clone, Debug)]
pub struct SynthResult {
    pub wavs: Vec<Vec<u8>>,
    pub seed: Option<String>,
    pub model: String,
    pub log: String,
}

#[derive(Debug)]
pub enum BackendError {
    BadRequest(String),
    Unavailable(String),
    Upstream {
        message: String,
        log: Option<String>,
    },
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Common interface implemented by each external TTS backend.
pub trait TtsBackend: Send + Sync {
    fn id(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn capabilities(&self) -> EngineCapabilities;
    fn status(&self) -> BoxFuture<'_, EngineStatus>;
    fn synthesize<'a>(
        &'a self,
        req: &'a SynthRequest,
    ) -> BoxFuture<'a, Result<SynthResult, BackendError>>;
    fn unload(&self) -> BoxFuture<'_, Result<Value, BackendError>>;
}

/// Irodori-TTS backend via `ComfyUI` (`comfy-router`) HTTP/WebSocket API.
pub struct IrodoriBackend {
    engine: Arc<Engine>,
}

impl IrodoriBackend {
    pub fn new(engine: Arc<Engine>) -> Self {
        Self { engine }
    }

    pub fn engine(&self) -> &Engine {
        &self.engine
    }
}

impl TtsBackend for IrodoriBackend {
    fn id(&self) -> &'static str {
        ENGINE_IRODORI
    }

    fn label(&self) -> &'static str {
        "Irodori-TTS"
    }

    fn capabilities(&self) -> EngineCapabilities {
        capabilities(&[
            ("voice_design", true),
            ("reference_clone", true),
            ("presets", false),
            ("emojis", true),
            ("multi_candidate", true),
        ])
    }

    fn status(&self) -> BoxFuture<'_, EngineStatus> {
        Box::pin(async {
            let models: Vec<ModelInfo> = MODELS
                .iter()
                .enumerate()
                .map(|(idx, m)| ModelInfo {
                    id: m.id.to_owned(),
                    label: m.label.to_owned(),
                    engine: ENGINE_IRODORI.to_owned(),
                    default: idx == 0,
                })
                .collect();
            let default_model = models.first().map(|m| m.id.clone());
            match self.engine.probe_runtime().await {
                Ok(_) => EngineStatus {
                    id: ENGINE_IRODORI.to_owned(),
                    label: self.label().to_owned(),
                    available: true,
                    models,
                    default_model,
                    capabilities: self.capabilities(),
                    presets: Vec::new(),
                    builtin_presets: Vec::new(),
                    custom_presets: Vec::new(),
                    error: None,
                },
                Err(error) => EngineStatus {
                    id: ENGINE_IRODORI.to_owned(),
                    label: self.label().to_owned(),
                    available: false,
                    models,
                    default_model,
                    capabilities: self.capabilities(),
                    presets: Vec::new(),
                    builtin_presets: Vec::new(),
                    custom_presets: Vec::new(),
                    error: Some(format!("{error:?}")),
                },
            }
        })
    }

    fn synthesize<'a>(
        &'a self,
        req: &'a SynthRequest,
    ) -> BoxFuture<'a, Result<SynthResult, BackendError>> {
        Box::pin(async move {
            let fallback_seed =
                u64::try_from(uuid::Uuid::new_v4().as_u128() & 0x001f_ffff_ffff_ffff).unwrap_or(0);
            let base_seed = crate::generation::parse_seed(&req.irodori.seed, fallback_seed)
                .map_err(BackendError::BadRequest)?;

            let mut uploaded_refs = Vec::new();
            if req.irodori.uses_references() {
                uploaded_refs.reserve(req.references.len());
                for path in &req.references {
                    let extension = path
                        .extension()
                        .and_then(|ext| ext.to_str())
                        .unwrap_or("wav");
                    let bytes = tokio::fs::read(path).await.map_err(|e| {
                        BackendError::BadRequest(format!("参照音声を読めません: {e}"))
                    })?;
                    let uploaded = self
                        .engine
                        .upload_reference(bytes, extension)
                        .await
                        .map_err(map_irodori_error)?;
                    uploaded_refs.push(uploaded);
                }
            }

            let output_prefix = format!("vd_{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
            let (workflow, save_ids) = req
                .irodori
                .build_comfy_workflow(&req.text_applied, &uploaded_refs, base_seed, &output_prefix)
                .map_err(BackendError::BadRequest)?;
            let comfy_mode = req
                .irodori
                .resolve_comfy_mode(!uploaded_refs.is_empty())
                .unwrap_or("text");
            let comfy_model = crate::generation::comfy_model_name(&req.irodori.model);
            let steps = req
                .irodori
                .num_steps
                .or_else(|| crate::generation::find_model(&req.irodori.model).map(|m| m.steps))
                .unwrap_or(40);

            let executed = self
                .engine
                .execute_workflow(&workflow, &save_ids)
                .await
                .map_err(map_irodori_error)?;

            let log = format!(
                "ComfyUI prompt_id: {}\nmodel: {} ({comfy_model})\nmode: {comfy_mode}\nseed: {base_seed}\nsteps: {steps}\ntext: {}\nreferences: {}",
                executed.prompt_id,
                req.irodori.model,
                req.text_applied,
                serde_json::to_string(&uploaded_refs).unwrap_or_else(|_| "[]".to_owned()),
            );

            Ok(SynthResult {
                wavs: executed.wavs,
                seed: Some(base_seed.to_string()),
                model: req.irodori.model.clone(),
                log,
            })
        })
    }

    fn unload(&self) -> BoxFuture<'_, Result<Value, BackendError>> {
        Box::pin(async { self.engine.free().await.map_err(map_irodori_error) })
    }
}

fn map_irodori_error(error: EngineError) -> BackendError {
    match error {
        EngineError::Failed {
            error_type,
            error,
            trace,
        } => BackendError::Upstream {
            message: crate::generation::error_message(&error_type, &error).to_owned(),
            log: Some(trace),
        },
        EngineError::Died(detail) => BackendError::Upstream {
            message: "ComfyUI との通信が途中で切れました。サーバーのログを確認して、もう一度お試しください。".to_owned(),
            log: Some(detail),
        },
        EngineError::Unavailable(detail) => BackendError::Unavailable(detail),
    }
}

/// `MioTTS` HTTP backend (`voice-desk-miotts`).
#[derive(Clone)]
pub struct MioTtsBackend {
    url: String,
    client: reqwest::Client,
}

impl MioTtsBackend {
    pub fn new(url: &str) -> Self {
        Self {
            url: url.trim_end_matches('/').to_owned(),
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(5))
                .build()
                .expect("HTTP client"),
        }
    }

    pub async fn list_presets(&self) -> Result<Value, BackendError> {
        let url = format!("{}/v1/presets", self.url);
        let resp = self
            .client
            .get(&url)
            .send()
            .await
            .map_err(|e| BackendError::Unavailable(format!("{url}: {e}")))?;
        parse_mio_json(resp, &url).await
    }

    pub async fn save_preset(
        &self,
        preset_id: &str,
        filename: &str,
        audio_bytes: Vec<u8>,
    ) -> Result<Value, BackendError> {
        let url = format!("{}/v1/presets", self.url);
        let part = reqwest::multipart::Part::bytes(audio_bytes).file_name(filename.to_owned());
        let form = reqwest::multipart::Form::new()
            .text("preset_id", preset_id.to_owned())
            .part("file", part);
        let resp = self
            .client
            .post(&url)
            .multipart(form)
            .send()
            .await
            .map_err(|e| BackendError::Unavailable(format!("{url}: {e}")))?;
        parse_mio_json(resp, &url).await
    }

    pub async fn delete_preset(&self, preset_id: &str) -> Result<Value, BackendError> {
        let url = format!("{}/v1/presets/{preset_id}", self.url);
        let resp = self
            .client
            .delete(&url)
            .send()
            .await
            .map_err(|e| BackendError::Unavailable(format!("{url}: {e}")))?;
        parse_mio_json(resp, &url).await
    }
}

async fn parse_mio_json(resp: reqwest::Response, url: &str) -> Result<Value, BackendError> {
    let status = resp.status();
    let body = resp.bytes().await.map_err(|e| BackendError::Upstream {
        message: format!("MioTTS 応答の読み取りに失敗しました: {e}"),
        log: None,
    })?;
    let parsed: Value = serde_json::from_slice(&body)
        .unwrap_or_else(|_| json!({"detail": String::from_utf8_lossy(&body).to_string()}));
    if status.is_success() {
        return Ok(parsed);
    }
    let detail = parsed["detail"]
        .as_str()
        .unwrap_or("MioTTS でエラーが発生しました。")
        .to_owned();
    if status.is_client_error() {
        Err(BackendError::BadRequest(detail))
    } else if status == reqwest::StatusCode::SERVICE_UNAVAILABLE {
        Err(BackendError::Unavailable(format!("{url}: {detail}")))
    } else {
        Err(BackendError::Upstream {
            message: detail,
            log: Some(parsed.to_string()),
        })
    }
}

impl TtsBackend for MioTtsBackend {
    fn id(&self) -> &'static str {
        ENGINE_MIO_TTS
    }

    fn label(&self) -> &'static str {
        "MioTTS"
    }

    fn capabilities(&self) -> EngineCapabilities {
        capabilities(&[
            ("voice_design", false),
            ("reference_clone", true),
            ("presets", true),
            ("emojis", false),
            ("multi_candidate", true),
        ])
    }

    fn status(&self) -> BoxFuture<'_, EngineStatus> {
        Box::pin(async {
            let models_url = format!("{}/v1/models", self.url);
            let models_resp = match self.client.get(&models_url).send().await {
                Ok(resp) => parse_mio_json(resp, &models_url).await,
                Err(error) => Err(BackendError::Unavailable(format!("{models_url}: {error}"))),
            };
            let presets_val = self.list_presets().await.unwrap_or_else(|_| json!({}));
            let to_vec = |key: &str| -> Vec<String> {
                presets_val[key]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            };
            match models_resp {
                Ok(val) => {
                    let default_model = val["default_model"].as_str().map(str::to_owned);
                    let models = val["models"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|item| {
                            let id = item["id"].as_str()?.to_owned();
                            let label = item["label"].as_str().unwrap_or(&id).to_owned();
                            let default = item["default"]
                                .as_bool()
                                .unwrap_or_else(|| default_model.as_deref() == Some(id.as_str()));
                            Some(ModelInfo {
                                id,
                                label,
                                engine: ENGINE_MIO_TTS.to_owned(),
                                default,
                            })
                        })
                        .collect();
                    EngineStatus {
                        id: ENGINE_MIO_TTS.to_owned(),
                        label: self.label().to_owned(),
                        available: true,
                        models,
                        default_model,
                        capabilities: self.capabilities(),
                        presets: to_vec("presets"),
                        builtin_presets: to_vec("builtin"),
                        custom_presets: to_vec("custom"),
                        error: None,
                    }
                }
                Err(error) => EngineStatus {
                    id: ENGINE_MIO_TTS.to_owned(),
                    label: self.label().to_owned(),
                    available: false,
                    models: Vec::new(),
                    default_model: None,
                    capabilities: self.capabilities(),
                    presets: Vec::new(),
                    builtin_presets: Vec::new(),
                    custom_presets: Vec::new(),
                    error: Some(format!("{error:?}")),
                },
            }
        })
    }

    fn synthesize<'a>(
        &'a self,
        req: &'a SynthRequest,
    ) -> BoxFuture<'a, Result<SynthResult, BackendError>> {
        Box::pin(async move {
            let reference = if let Some(path) = req.references.first() {
                let bytes = tokio::fs::read(path)
                    .await
                    .map_err(|e| BackendError::BadRequest(format!("参照音声を読めません: {e}")))?;
                Some(json!({
                    "type": "base64",
                    "data": BASE64.encode(bytes),
                }))
            } else {
                req.preset_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|preset_id| {
                        json!({
                            "type": "preset",
                            "preset_id": preset_id,
                        })
                    })
            };

            let mut llm = serde_json::to_value(&req.llm).unwrap_or_else(|_| json!({}));
            if let Some(obj) = llm.as_object_mut()
                && !req.irodori.model.trim().is_empty()
            {
                obj.insert("model".into(), json!(req.irodori.model.trim()));
            }

            let mut payload = json!({
                "text": req.text_applied,
                "llm": llm,
                "output": { "format": "base64" },
            });
            if let Some(reference) = reference {
                payload["reference"] = reference;
            }

            let count = req.irodori.num_candidates.clamp(1, 32);
            let url = format!("{}/v1/tts", self.url);
            let mut wavs = Vec::with_capacity(usize::try_from(count).unwrap_or(1));
            let mut resolved_model = req.irodori.model.clone();
            let mut logs = Vec::new();

            for idx in 0..count {
                let resp = self
                    .client
                    .post(&url)
                    .json(&payload)
                    .send()
                    .await
                    .map_err(|e| BackendError::Unavailable(format!("{url}: {e}")))?;
                let reply = parse_mio_json(resp, &url).await?;
                let encoded = reply["audio"]
                    .as_str()
                    .ok_or_else(|| BackendError::Upstream {
                        message: "MioTTS から音声データが返されませんでした。".to_owned(),
                        log: Some(reply.to_string()),
                    })?;
                let wav = BASE64.decode(encoded).map_err(|e| BackendError::Upstream {
                    message: format!("MioTTS の音声デコードに失敗しました: {e}"),
                    log: None,
                })?;
                if let Some(m) = reply["model"].as_str() {
                    m.clone_into(&mut resolved_model);
                }
                let audio_sec = reply["audio_sec"].as_f64().unwrap_or(0.0);
                let rtf = reply["rtf"].as_f64().unwrap_or(0.0);
                logs.push(format!(
                    "MioTTS #{}: model={resolved_model} audio={audio_sec:.2}s rtf={rtf:.3}",
                    idx + 1
                ));
                wavs.push(wav);
            }

            let trimmed_seed = req.irodori.seed.trim();
            let seed = if trimmed_seed.is_empty() {
                Some("0".to_owned())
            } else {
                Some(trimmed_seed.to_owned())
            };

            Ok(SynthResult {
                wavs,
                seed,
                model: resolved_model,
                log: logs.join("\n"),
            })
        })
    }

    fn unload(&self) -> BoxFuture<'_, Result<Value, BackendError>> {
        Box::pin(async {
            let url = format!("{}/unload", self.url);
            let resp = self
                .client
                .post(&url)
                .send()
                .await
                .map_err(|e| BackendError::Unavailable(format!("{url}: {e}")))?;
            parse_mio_json(resp, &url).await
        })
    }
}

/// Registry of configured TTS backends.
pub struct BackendRegistry {
    irodori: Option<Arc<IrodoriBackend>>,
    mio_tts: Option<Arc<MioTtsBackend>>,
}

impl BackendRegistry {
    pub fn new(irodori: Option<Arc<Engine>>, mio_tts_url: Option<&str>) -> Self {
        Self {
            irodori: irodori.map(|e| Arc::new(IrodoriBackend::new(e))),
            mio_tts: mio_tts_url.map(|u| Arc::new(MioTtsBackend::new(u))),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn TtsBackend>> {
        match id {
            ENGINE_IRODORI => self
                .irodori
                .as_ref()
                .map(|b| Arc::clone(b) as Arc<dyn TtsBackend>),
            ENGINE_MIO_TTS => self
                .mio_tts
                .as_ref()
                .map(|b| Arc::clone(b) as Arc<dyn TtsBackend>),
            _ => None,
        }
    }

    pub fn irodori(&self) -> Option<&IrodoriBackend> {
        self.irodori.as_deref()
    }

    pub fn mio_tts(&self) -> Option<&MioTtsBackend> {
        self.mio_tts.as_deref()
    }

    pub fn all(&self) -> Vec<Arc<dyn TtsBackend>> {
        let mut list: Vec<Arc<dyn TtsBackend>> = Vec::new();
        if let Some(b) = &self.irodori {
            list.push(Arc::clone(b) as Arc<dyn TtsBackend>);
        }
        if let Some(b) = &self.mio_tts {
            list.push(Arc::clone(b) as Arc<dyn TtsBackend>);
        }
        list
    }
}
