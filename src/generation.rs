//! Generation requests: validation, `ComfyUI` workflow construction, emoji palette, and messages.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

/// What the server, the screen and the backend need to know about a model; nothing else repeats it.
#[derive(Debug, PartialEq, Serialize)]
pub struct Model {
    pub id: &'static str,
    #[serde(skip)]
    pub comfy_name: &'static str,
    pub label: &'static str,
    /// Steps used when the request leaves `num_steps` blank.
    pub steps: u32,
    /// `MeanFlow` checkpoints ignore CFG and the Sway schedule.
    pub meanflow: bool,
    /// Quantized checkpoints run only on CUDA in bf16.
    pub quantized: bool,
    /// Lowest CUDA compute capability the checkpoint runs on.
    pub min_cuda_capability: Option<(u32, u32)>,
}

const fn model(
    id: &'static str,
    comfy_name: &'static str,
    label: &'static str,
    steps: u32,
) -> Model {
    Model {
        id,
        comfy_name,
        label,
        steps,
        meanflow: false,
        quantized: false,
        min_cuda_capability: None,
    }
}

pub const MODELS: &[Model] = &[
    model(
        "Aratako/Irodori-TTS-v4.1-Small",
        "Irodori-TTS-v4.1-Small",
        "標準",
        40,
    ),
    model(
        "phasefield-audio/Irodori-TTS-v4.1-Anime",
        "Irodori-TTS-v4.1-Anime",
        "Anime",
        40,
    ),
    Model {
        meanflow: true,
        ..model(
            "Aratako/Irodori-TTS-v4.1-Small-MF",
            "Irodori-TTS-v4.1-Small-MF",
            "MF（高速）",
            4,
        )
    },
    model(
        "Aratako/Irodori-TTS-v4-Large",
        "Irodori-TTS-v4-Large",
        "Large（通常版）",
        40,
    ),
    Model {
        quantized: true,
        ..model(
            "Aratako/Irodori-TTS-v4-Large-Quantized/int8-weight-only",
            "Irodori-TTS-v4-Large-Quantized/int8-weight-only",
            "Large（省メモリ・INT8）",
            40,
        )
    },
    Model {
        quantized: true,
        min_cuda_capability: Some((8, 0)),
        ..model(
            "Aratako/Irodori-TTS-v4-Large-Quantized/int4-weight-only",
            "Irodori-TTS-v4-Large-Quantized/int4-weight-only",
            "Large（省メモリ・INT4）",
            40,
        )
    },
];

pub fn find_model(id: &str) -> Option<&'static Model> {
    MODELS.iter().find(|m| m.id == id || m.comfy_name == id)
}

/// Maps a `voice-desk` model identifier to ComfyUI-IrodoriTTS `model_name`.
pub fn comfy_model_name(id: &str) -> &str {
    if let Some(m) = find_model(id) {
        return m.comfy_name;
    }
    id.strip_prefix("Aratako/")
        .or_else(|| id.strip_prefix("phasefield-audio/"))
        .unwrap_or(id)
}
pub const MODES: &[(&str, &str)] = &[
    ("design", "言葉で声を作る（ボイスデザイン）"),
    ("clone", "お手本の声に似せる（ボイスクローン）"),
    ("both", "お手本の声＋話し方を指定"),
    ("auto", "文章だけでおまかせ"),
];
const EMOJI_CATEGORIES: &[(&str, &[&str])] = &[
    (
        "ポジティブ",
        &[
            "楽しげ",
            "笑い",
            "喜び",
            "優しく",
            "安堵",
            "得意げ",
            "力強く",
        ],
    ),
    (
        "ネガティブ",
        &[
            "泣き声",
            "怒り",
            "心配",
            "慌てる",
            "震え声",
            "苦しげ",
            "悲鳴",
            "呆れ",
            "舌打ち",
        ],
    ),
    (
        "その他の感情",
        &["驚き", "疑問", "照れ", "からかう", "懇願", "眠そう", "酔う"],
    ),
    (
        "話し方・演出",
        &[
            "囁き",
            "早口",
            "ゆっくり",
            "勢いよく",
            "朗読",
            "間",
            "エコー",
            "電話越し",
            "相槌",
            "寝言",
            "口を塞ぐ",
        ],
    ),
    (
        "息・口などの音",
        &[
            "吐息",
            "息切れ",
            "息をのむ",
            "あくび",
            "喘ぎ",
            "咳・鼻",
            "リップノイズ",
            "舐める音",
            "飲み込む",
            "嗅ぐ音",
            "鼻歌",
        ],
    ),
];
/// Built-in Irodori-TTS emoji palette item (matches upstream `EMOJI_PALETTE_ITEMS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EmojiItem {
    pub emoji: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

pub const EMOJI_PALETTE: &[EmojiItem] = &[
    EmojiItem {
        emoji: "👂",
        label: "囁き",
        description: "耳元の音",
    },
    EmojiItem {
        emoji: "😮‍💨",
        label: "吐息",
        description: "溜息、寝息",
    },
    EmojiItem {
        emoji: "⏸️",
        label: "間",
        description: "沈黙",
    },
    EmojiItem {
        emoji: "🤭",
        label: "笑い",
        description: "くすくす、含み笑い",
    },
    EmojiItem {
        emoji: "🥵",
        label: "喘ぎ",
        description: "うめき声、唸り声",
    },
    EmojiItem {
        emoji: "📢",
        label: "エコー",
        description: "リバーブ",
    },
    EmojiItem {
        emoji: "😏",
        label: "からかう",
        description: "甘えるように",
    },
    EmojiItem {
        emoji: "🥺",
        label: "震え声",
        description: "自信なさげに",
    },
    EmojiItem {
        emoji: "🌬️",
        label: "息切れ",
        description: "荒い息遣い、呼吸音",
    },
    EmojiItem {
        emoji: "😮",
        label: "息をのむ",
        description: "Gasp",
    },
    EmojiItem {
        emoji: "👅",
        label: "舐める音",
        description: "咀嚼音、水音",
    },
    EmojiItem {
        emoji: "💋",
        label: "リップノイズ",
        description: "Lip smack",
    },
    EmojiItem {
        emoji: "🫶",
        label: "優しく",
        description: "Tenderly",
    },
    EmojiItem {
        emoji: "😭",
        label: "泣き声",
        description: "嗚咽、悲しみ",
    },
    EmojiItem {
        emoji: "😱",
        label: "悲鳴",
        description: "叫び、絶叫",
    },
    EmojiItem {
        emoji: "😪",
        label: "眠そう",
        description: "気だるげに",
    },
    EmojiItem {
        emoji: "😴",
        label: "寝言",
        description: "いびき",
    },
    EmojiItem {
        emoji: "⏩",
        label: "早口",
        description: "一気に、急いで",
    },
    EmojiItem {
        emoji: "📞",
        label: "電話越し",
        description: "スピーカー越し",
    },
    EmojiItem {
        emoji: "🐢",
        label: "ゆっくり",
        description: "Slowly",
    },
    EmojiItem {
        emoji: "🥤",
        label: "飲み込む",
        description: "唾を飲む音",
    },
    EmojiItem {
        emoji: "🤧",
        label: "咳・鼻",
        description: "咳き込み、鼻すすり",
    },
    EmojiItem {
        emoji: "😒",
        label: "舌打ち",
        description: "Tutting",
    },
    EmojiItem {
        emoji: "😰",
        label: "慌てる",
        description: "動揺、緊張、どもり",
    },
    EmojiItem {
        emoji: "😆",
        label: "喜び",
        description: "嬉しそうに",
    },
    EmojiItem {
        emoji: "💥",
        label: "勢いよく",
        description: "力強い勢い",
    },
    EmojiItem {
        emoji: "😠",
        label: "怒り",
        description: "不満げ、拗ねる",
    },
    EmojiItem {
        emoji: "😲",
        label: "驚き",
        description: "感嘆",
    },
    EmojiItem {
        emoji: "🥱",
        label: "あくび",
        description: "Yawn",
    },
    EmojiItem {
        emoji: "😖",
        label: "苦しげ",
        description: "Agonizingly",
    },
    EmojiItem {
        emoji: "😟",
        label: "心配",
        description: "不安そうに",
    },
    EmojiItem {
        emoji: "🫣",
        label: "照れ",
        description: "恥ずかしそうに",
    },
    EmojiItem {
        emoji: "🙄",
        label: "呆れ",
        description: "Exasperatedly",
    },
    EmojiItem {
        emoji: "😊",
        label: "楽しげ",
        description: "嬉しそうに",
    },
    EmojiItem {
        emoji: "😎",
        label: "得意げ",
        description: "自信ありげに",
    },
    EmojiItem {
        emoji: "👌",
        label: "相槌",
        description: "頷く音",
    },
    EmojiItem {
        emoji: "🙏",
        label: "懇願",
        description: "お願いするように",
    },
    EmojiItem {
        emoji: "🥴",
        label: "酔う",
        description: "Drunkenly",
    },
    EmojiItem {
        emoji: "🎵",
        label: "鼻歌",
        description: "Humming",
    },
    EmojiItem {
        emoji: "🤐",
        label: "口を塞ぐ",
        description: "Muffled",
    },
    EmojiItem {
        emoji: "😌",
        label: "安堵",
        description: "満足げに",
    },
    EmojiItem {
        emoji: "🤔",
        label: "疑問",
        description: "Questioning",
    },
    EmojiItem {
        emoji: "💪",
        label: "力強く",
        description: "力を込めて",
    },
    EmojiItem {
        emoji: "👃",
        label: "嗅ぐ音",
        description: "匂いを嗅ぐ音",
    },
    EmojiItem {
        emoji: "📖",
        label: "朗読",
        description: "ナレーション",
    },
];

pub const MAX_TEXT_CHARS: usize = 10_000;
const MAX_RAW_CHARS: usize = 500;
pub const MAX_REFERENCES: usize = 16;

/// What the browser sends. Missing fields take the Gradio version's initial values.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(default)]
pub struct GenerateRequest {
    pub engine: Option<String>,
    pub model: String,
    pub mode: String,
    pub caption: String,
    pub preset_id: Option<String>,
    pub source_generation_id: Option<i64>,
    pub llm: crate::backend::MioLlmParams,
    pub reference_ids: Vec<i64>,
    /// A registered voice; its model, speaking style and reference replace the fields above.
    pub voice_id: Option<i64>,
    pub text: String,
    pub dictionary_enabled: bool,
    pub speed: f64,
    /// Seconds of silence appended to the end.
    pub silence: f64,
    /// Blank takes the model's own step count.
    pub num_steps: Option<u32>,
    pub num_candidates: u32,
    pub duration_scale: f64,
    pub seed: String,
    pub seconds: String,
    pub cfg_scale_text: f64,
    pub cfg_scale_caption: f64,
    pub cfg_scale_speaker: f64,
    /// Blank devices and precisions take the engine's first choices (bf16 where offered).
    pub model_device: String,
    pub model_precision: String,
    pub codec_device: String,
    pub codec_precision: String,
    pub t_schedule_mode: String,
    pub sway_coeff: f64,
    pub cfg_guidance_mode: String,
    pub context_kv_cache: bool,
    pub cfg_scale_raw: String,
    pub speaker_kv_scale_raw: String,
    pub max_text_len_raw: String,
    pub max_caption_len_raw: String,
    pub truncation_factor_raw: String,
    pub rescale_k_raw: String,
    pub rescale_sigma_raw: String,
    pub lora_adapter_raw: String,
    pub cfg_min_t: f64,
    pub cfg_max_t: f64,
}

impl Default for GenerateRequest {
    fn default() -> Self {
        Self {
            engine: None,
            model: MODELS[0].id.into(),
            mode: "design".into(),
            caption: String::new(),
            preset_id: None,
            source_generation_id: None,
            llm: crate::backend::MioLlmParams::default(),
            reference_ids: Vec::new(),
            voice_id: None,
            text: String::new(),
            dictionary_enabled: true,
            speed: 1.0,
            silence: 0.0,
            num_steps: None,
            num_candidates: 1,
            duration_scale: 1.0,
            seed: String::new(),
            seconds: String::new(),
            cfg_scale_text: 3.0,
            cfg_scale_caption: 4.0,
            cfg_scale_speaker: 5.0,
            model_device: String::new(),
            model_precision: String::new(),
            codec_device: String::new(),
            codec_precision: String::new(),
            t_schedule_mode: "linear".into(),
            sway_coeff: -1.0,
            cfg_guidance_mode: "independent".into(),
            context_kv_cache: true,
            cfg_scale_raw: String::new(),
            speaker_kv_scale_raw: String::new(),
            max_text_len_raw: String::new(),
            max_caption_len_raw: String::new(),
            truncation_factor_raw: String::new(),
            rescale_k_raw: String::new(),
            rescale_sigma_raw: String::new(),
            lora_adapter_raw: String::new(),
            cfg_min_t: 0.5,
            cfg_max_t: 1.0,
        }
    }
}

/// Device choices reported by the engine.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
pub struct Runtime {
    pub devices: Vec<String>,
    pub precisions: std::collections::BTreeMap<String, Vec<String>>,
    pub max_candidates: u32,
    /// Compute capability of the engine's CUDA device, when it has one.
    #[serde(default)]
    pub cuda_capability: Option<(u32, u32)>,
}

impl GenerateRequest {
    pub fn uses_references(&self) -> bool {
        matches!(self.mode.as_str(), "clone" | "both")
    }

    /// Takes the model, speaking style and reference from a registered voice.
    pub fn voiced_by(&mut self, model: &str, caption: &str) {
        model.clone_into(&mut self.model);
        caption.clone_into(&mut self.caption);
        self.mode = if caption.trim().is_empty() {
            "clone"
        } else {
            "both"
        }
        .into();
        self.reference_ids.clear();
    }

    /// Fills blank devices and precisions with the engine's first choices.
    fn fill_runtime_defaults(&mut self, runtime: &Runtime) {
        for (device, precision) in [
            (&mut self.model_device, &mut self.model_precision),
            (&mut self.codec_device, &mut self.codec_precision),
        ] {
            if device.is_empty()
                && let Some(first) = runtime.devices.first()
            {
                first.clone_into(device);
            }
            if precision.is_empty()
                && let Some(first) = runtime
                    .precisions
                    .get(device.as_str())
                    .and_then(|p| p.first())
            {
                first.clone_into(precision);
            }
        }
    }

    /// Checks the request before any work starts and settles the model precision;
    /// the message is shown to the user. `references` counts the audio the engine will get.
    pub fn validate(&mut self, runtime: &Runtime, references: usize) -> Result<(), String> {
        self.fill_runtime_defaults(runtime);
        let Some(model) = find_model(&self.model) else {
            return Err("モデルと声の作り方を一覧から選んでください。".into());
        };
        if !MODES.iter().any(|(id, _)| *id == self.mode) {
            return Err("モデルと声の作り方を一覧から選んでください。".into());
        }
        if self.text.trim().is_empty() {
            return Err("文章が空欄です。文章欄に読み上げたい文章を入力してください。".into());
        }
        if self.uses_references() && references == 0 {
            return Err(
                "お手本の音声がありません。声の設定に音声ファイルを追加してください。".into(),
            );
        }
        if self.reference_ids.len() > MAX_REFERENCES {
            return Err(format!("お手本の音声は{MAX_REFERENCES}件までです。"));
        }
        if self.text.chars().count() > MAX_TEXT_CHARS
            || self.caption.chars().count() > MAX_TEXT_CHARS
        {
            return Err(format!("文章と声の説明は{MAX_TEXT_CHARS}文字までです。"));
        }
        let raw = [
            &self.seed,
            &self.seconds,
            &self.cfg_scale_raw,
            &self.speaker_kv_scale_raw,
            &self.max_text_len_raw,
            &self.max_caption_len_raw,
            &self.truncation_factor_raw,
            &self.rescale_k_raw,
            &self.rescale_sigma_raw,
            &self.lora_adapter_raw,
        ];
        if raw
            .iter()
            .any(|value| value.chars().count() > MAX_RAW_CHARS)
        {
            return Err(format!("任意の入力欄は{MAX_RAW_CHARS}文字までです。"));
        }
        if !(0.75..=1.5).contains(&self.speed) {
            return Err("話速は0.75～1.50倍で指定してください。".into());
        }
        if !(0.0..=10.0).contains(&self.silence) {
            return Err("末尾の無音は0～10秒で指定してください。".into());
        }
        let ranges = [
            (
                "生成の計算回数",
                f64::from(self.num_steps.unwrap_or(model.steps)),
                1.0,
                120.0,
            ),
            (
                "生成する候補数",
                f64::from(self.num_candidates),
                1.0,
                f64::from(runtime.max_candidates),
            ),
            ("生成する長さの倍率", self.duration_scale, 0.5, 1.5),
            ("文章への忠実さ", self.cfg_scale_text, 0.0, 10.0),
            ("声の説明の反映度", self.cfg_scale_caption, 0.0, 10.0),
            ("お手本の声の反映度", self.cfg_scale_speaker, 0.0, 10.0),
            ("Swayの調整値", self.sway_coeff, -1.0, 1.5),
        ];
        for (label, value, min, max) in ranges {
            if !(min..=max).contains(&value) {
                return Err(format!("{label}は{min}～{max}で指定してください。"));
            }
        }
        if !self.cfg_min_t.is_finite() || !self.cfg_max_t.is_finite() {
            return Err("条件反映の開始位置と終了位置は数値で指定してください。".into());
        }
        self.model_precision =
            resolve_model_precision(model, &self.model_device, &self.model_precision, runtime)?;
        let supports = |device: &str, precision: &str| {
            runtime.devices.iter().any(|d| d == device)
                && runtime
                    .precisions
                    .get(device)
                    .is_some_and(|p| p.iter().any(|p| p == precision))
        };
        if !supports(&self.model_device, &self.model_precision)
            || !supports(&self.codec_device, &self.codec_precision)
        {
            return Err("使う機器と計算精度を一覧から選んでください。".into());
        }
        if !["linear", "sway"].contains(&self.t_schedule_mode.as_str())
            || !["independent", "joint", "alternating"].contains(&self.cfg_guidance_mode.as_str())
        {
            return Err("計算の進め方と条件を反映する方式を一覧から選んでください。".into());
        }
        Ok(())
    }

    /// Maps `voice-desk` mode + caption + reference presence to the `ComfyUI` `IrodoriTTSGenerate` mode.
    pub fn resolve_comfy_mode(&self, has_references: bool) -> Result<&'static str, String> {
        let has_caption = !self.caption.trim().is_empty();
        match self.mode.as_str() {
            "auto" => Ok("text"),
            "design" => Ok(if has_caption { "text_caption" } else { "text" }),
            "clone" => {
                if has_references {
                    Ok("text_reference")
                } else {
                    Err(
                        "お手本の音声がありません。声の設定に音声ファイルを追加してください。"
                            .into(),
                    )
                }
            }
            "both" => {
                if !has_references {
                    Err(
                        "お手本の音声がありません。声の設定に音声ファイルを追加してください。"
                            .into(),
                    )
                } else if has_caption {
                    Ok("text_caption_reference")
                } else {
                    Ok("text_reference")
                }
            }
            _ => Err("モデルと声の作り方を一覧から選んでください。".into()),
        }
    }

    /// Builds a `ComfyUI` prompt workflow graph for `IrodoriTTSGenerate` + `IrodoriTTSSaveAudio`
    /// (plus `IrodoriTTSLoadReferenceAudios` when references are required).
    ///
    /// Returns `(prompt_graph, save_node_ids)` where `save_node_ids` is ordered by candidate index.
    pub fn build_comfy_workflow(
        &self,
        text_applied: &str,
        uploaded_references: &[String],
        base_seed: u64,
        output_prefix: &str,
    ) -> Result<(Value, Vec<String>), String> {
        let comfy_mode = self.resolve_comfy_mode(!uploaded_references.is_empty())?;
        let use_reference = matches!(comfy_mode, "text_reference" | "text_caption_reference");
        let seconds = parse_seconds(&self.seconds)?;
        let count = self.num_candidates.clamp(1, 32);

        let mut graph = Map::new();
        if use_reference {
            graph.insert(
                "ref_load".to_owned(),
                json!({
                    "class_type": "IrodoriTTSLoadReferenceAudios",
                    // ComfyUI reserves bare JSON arrays in node inputs for `[node_id, slot]` links;
                    // MultiCombo list widget values must be wrapped in `{"__value__": [...]}`.
                    "inputs": { "files": { "__value__": uploaded_references } },
                }),
            );
        }

        let mut save_ids = Vec::with_capacity(usize::try_from(count).unwrap_or(1));
        for index in 0..count {
            let gen_id = format!("gen_{index}");
            let save_id = format!("save_{index}");
            let seed = base_seed.wrapping_add(u64::from(index));
            graph.insert(
                gen_id.clone(),
                self.build_generate_node(comfy_mode, text_applied, seed, seconds, use_reference),
            );
            graph.insert(
                save_id.clone(),
                json!({
                    "class_type": "IrodoriTTSSaveAudio",
                    "inputs": {
                        "audio": [gen_id, 0],
                        "filename_prefix": format!("{output_prefix}_{:02}", index + 1),
                        "directory": "voice-desk",
                        "format": "wav",
                        "bitrate": "192",
                        "bit_depth": "16",
                    },
                }),
            );
            save_ids.push(save_id);
        }
        Ok((Value::Object(graph), save_ids))
    }

    fn build_generate_node(
        &self,
        comfy_mode: &str,
        text_applied: &str,
        seed: u64,
        seconds: f64,
        use_reference: bool,
    ) -> Value {
        let use_caption = matches!(comfy_mode, "text_caption" | "text_caption_reference");
        let steps = self
            .num_steps
            .or_else(|| find_model(&self.model).map(|m| m.steps))
            .unwrap_or(40);
        let device = if self.model_device.trim().is_empty() {
            "auto"
        } else {
            self.model_device.trim()
        };
        let precision = if device == "cpu" {
            "fp32"
        } else if self.model_precision.trim().is_empty() {
            "bf16"
        } else {
            self.model_precision.trim()
        };
        let codec_device = if self.codec_device.trim().is_empty() {
            "cpu"
        } else {
            self.codec_device.trim()
        };
        let lora_adapter = if self.lora_adapter_raw.trim().is_empty() {
            "none"
        } else {
            self.lora_adapter_raw.trim()
        };

        let mut inputs = Map::new();
        inputs.insert("mode".to_owned(), json!(comfy_mode));
        inputs.insert("text".to_owned(), json!(text_applied));
        inputs.insert("seed".to_owned(), json!(seed));
        inputs.insert("steps".to_owned(), json!(steps));
        inputs.insert("cfg_text".to_owned(), json!(self.cfg_scale_text));
        inputs.insert("cfg_reference".to_owned(), json!(self.cfg_scale_speaker));
        inputs.insert("cfg_caption".to_owned(), json!(self.cfg_scale_caption));
        inputs.insert("seconds".to_owned(), json!(seconds));
        inputs.insert("duration_scale".to_owned(), json!(self.duration_scale));
        inputs.insert("device".to_owned(), json!(device));
        inputs.insert("precision".to_owned(), json!(precision));
        inputs.insert("codec_device".to_owned(), json!(codec_device));
        inputs.insert("allow_download".to_owned(), json!(true));
        inputs.insert(
            "caption".to_owned(),
            json!(if use_caption {
                self.caption.as_str()
            } else {
                ""
            }),
        );
        if use_reference {
            inputs.insert("reference_audio".to_owned(), json!(["ref_load", 0]));
        }
        inputs.insert("unload_after_generate".to_owned(), json!(false));
        inputs.insert(
            "model_name".to_owned(),
            json!(comfy_model_name(&self.model)),
        );
        inputs.insert("dynamic_vram".to_owned(), json!(true));
        inputs.insert("lora_adapter".to_owned(), json!(lora_adapter));
        json!({
            "class_type": "IrodoriTTSGenerate",
            "inputs": Value::Object(inputs),
        })
    }
}

/// Parses an optional seed string; blank uses `fallback`.
pub fn parse_seed(raw: &str, fallback: u64) -> Result<u64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(fallback);
    }
    trimmed
        .parse::<u64>()
        .map_err(|_| "シード値は0以上の整数で指定してください。".to_owned())
}

/// Parses an optional fixed duration in seconds; blank means automatic (`0.0`).
pub fn parse_seconds(raw: &str) -> Result<f64, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(0.0);
    }
    let parsed = trimmed
        .parse::<f64>()
        .map_err(|_| "秒数は0～30の数値で指定してください。".to_owned())?;
    if !parsed.is_finite() || !(0.0..=30.0).contains(&parsed) {
        return Err("秒数は0～30の数値で指定してください。".to_owned());
    }
    Ok(parsed)
}

/// The model precision to run with. Quantized checkpoints need CUDA with bf16, and some a
/// newer GPU (`EasyIrodoriTTS` v2.0 `resolve_model_precision`); other models keep the request.
pub fn resolve_model_precision(
    model: &Model,
    device: &str,
    requested: &str,
    runtime: &Runtime,
) -> Result<String, String> {
    if !model.quantized {
        return Ok(requested.to_owned());
    }
    let bf16 = runtime
        .precisions
        .get(device)
        .is_some_and(|p| p.iter().any(|p| p == "bf16"));
    if device != "cuda" || !runtime.devices.iter().any(|d| d == "cuda") {
        return Err("量子化版はNVIDIA GPU専用です。通常版を選ぶか、音声生成に使う機器をcudaにしてください。".into());
    }
    if !bf16 {
        return Err("量子化版にはBF16対応のNVIDIA GPUが必要です。通常版を選んでください。".into());
    }
    if let Some(minimum) = model.min_cuda_capability
        && runtime.cuda_capability.is_none_or(|have| have < minimum)
    {
        return Err(format!(
            "{}にはAmpere以降（RTX 30シリーズ以降が目安）のNVIDIA GPUが必要です。INT8版または通常版を選んでください。",
            model.label
        ));
    }
    Ok("bf16".into())
}

/// Trims and checks a voice name.
pub fn voice_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control) {
        return Err("話者名を1行・1～80文字で入力してください。");
    }
    Ok(name.to_owned())
}

/// Puts bf16 first wherever a device offers it, making it the default precision.
pub fn prefer_bf16(runtime: &mut Runtime) {
    for precisions in runtime.precisions.values_mut() {
        if let Some(index) = precisions.iter().position(|p| p == "bf16") {
            let bf16 = precisions.remove(index);
            precisions.insert(0, bf16);
        }
    }
}

/// Maps an engine exception to the Gradio version's user message.
pub fn error_message(error_type: &str, error: &str) -> &'static str {
    let error = error.to_lowercase();
    if error.contains("out of memory") {
        "GPUメモリが不足しました。他のAIアプリ等を閉じるか、候補数や文章の長さを減らして再度お試しください。"
    } else if ["connection", "download", "offline", "timeout"]
        .iter()
        .any(|word| error.contains(word))
    {
        "モデルの取得または通信でエラーが発生しました。インターネット接続を確認して再度お試しください。"
    } else if error_type == "ValueError" {
        "入力値を確認してください。数値欄には数値を入力し、任意の項目は空欄にできます。"
    } else {
        "生成できませんでした。入力や設定を確認してください。原因は下の「詳しい実行記録」で確認できます。"
    }
}

/// Returns the built-in grouped emoji palette in pure Rust so the UI never breaks on startup.
pub fn default_emoji_groups() -> Vec<Value> {
    let items: Vec<Value> = EMOJI_PALETTE
        .iter()
        .map(|item| {
            json!({
                "emoji": item.emoji,
                "label": item.label,
                "description": item.description,
            })
        })
        .collect();
    emoji_groups(&items)
}

/// Groups palette items into the studio's tabs; unknown labels go last.
pub fn emoji_groups(items: &[Value]) -> Vec<Value> {
    let label = |item: &Value| item["label"].as_str().unwrap_or_default().to_owned();
    let mut used = std::collections::HashSet::new();
    let mut groups = Vec::new();
    for (title, labels) in EMOJI_CATEGORIES {
        let group: Vec<&Value> = labels
            .iter()
            .filter_map(|wanted| items.iter().find(|item| label(item) == *wanted))
            .filter(|item| used.insert(label(item)))
            .collect();
        if !group.is_empty() {
            groups.push(json!({"title": title, "items": group}));
        }
    }
    let rest: Vec<&Value> = items
        .iter()
        .filter(|item| !used.contains(&label(item)))
        .collect();
    if !rest.is_empty() {
        groups.push(json!({"title": "その他", "items": rest}));
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> Runtime {
        Runtime {
            devices: vec!["cuda".into(), "cpu".into()],
            precisions: [
                ("cuda".into(), vec!["fp32".into(), "bf16".into()]),
                ("cpu".into(), vec!["fp32".into()]),
            ]
            .into_iter()
            .collect(),
            max_candidates: 32,
            cuda_capability: Some((8, 6)),
        }
    }

    fn request() -> GenerateRequest {
        GenerateRequest {
            text: "こんにちは。".into(),
            ..GenerateRequest::default()
        }
    }

    fn rejects(change: impl FnOnce(&mut GenerateRequest)) {
        let mut req = request();
        change(&mut req);
        assert!(req.validate(&runtime(), 1).is_err(), "accepted {req:?}");
    }

    #[test]
    fn defaults_are_valid() {
        assert_eq!(request().validate(&runtime(), 0), Ok(()));
    }

    #[test]
    fn rejects_blank_text_and_missing_references() {
        rejects(|r| r.text = " \n".into());
        for mode in ["clone", "both"] {
            let mut req = request();
            req.mode = mode.into();
            assert!(req.validate(&runtime(), 0).is_err(), "{mode}");
            assert_eq!(req.validate(&runtime(), 1), Ok(()), "{mode}");
        }
    }

    #[test]
    fn rejects_unknown_choices() {
        rejects(|r| r.model = "someone/else".into());
        rejects(|r| r.mode = "sing".into());
        rejects(|r| r.model_device = "mps".into());
        rejects(|r| {
            r.codec_device = "cpu".into();
            r.codec_precision = "bf16".into();
        });
        rejects(|r| r.t_schedule_mode = "cosine".into());
        rejects(|r| r.cfg_guidance_mode = "mixed".into());
    }

    #[test]
    fn rejects_values_outside_the_slider_ranges() {
        rejects(|r| r.speed = 0.7);
        rejects(|r| r.speed = 1.55);
        rejects(|r| r.speed = f64::NAN);
        rejects(|r| r.silence = -0.1);
        rejects(|r| r.silence = 10.5);
        rejects(|r| r.silence = f64::NAN);
        rejects(|r| r.num_steps = Some(0));
        rejects(|r| r.num_steps = Some(121));
        rejects(|r| r.num_candidates = 0);
        rejects(|r| r.num_candidates = 33);
        rejects(|r| r.duration_scale = 1.6);
        rejects(|r| r.cfg_scale_speaker = -0.1);
        rejects(|r| r.sway_coeff = 2.0);
        rejects(|r| r.cfg_min_t = f64::INFINITY);
        rejects(|r| r.text = "あ".repeat(MAX_TEXT_CHARS + 1));
        rejects(|r| r.lora_adapter_raw = "x".repeat(MAX_RAW_CHARS + 1));
        rejects(|r| r.reference_ids = vec![1; MAX_REFERENCES + 1]);
        let mut edge = request();
        edge.speed = 1.5;
        edge.silence = 10.0;
        edge.num_steps = Some(120);
        edge.num_candidates = 32;
        edge.model_device = "cuda".into();
        edge.model_precision = "bf16".into();
        assert_eq!(edge.validate(&runtime(), 0), Ok(()));
    }

    #[test]
    fn comfy_workflow_maps_modes_models_candidates_and_references() {
        let mut req = request();
        req.caption = "低い声".into();
        req.num_candidates = 2;
        req.duration_scale = 1.1;
        req.cfg_scale_text = 3.5;
        req.cfg_scale_caption = 4.5;
        req.cfg_scale_speaker = 5.5;
        req.model_device = "cuda".into();
        req.model_precision = "bf16".into();
        req.codec_device = "cpu".into();

        // design with caption -> text_caption, 2 candidates with incrementing seeds
        let (graph, save_ids) = req
            .build_comfy_workflow("いろどり", &[], 42, "vd_test")
            .unwrap();
        assert_eq!(save_ids, ["save_0", "save_1"]);
        assert!(
            graph.get("ref_load").is_none(),
            "design mode omits ref_load"
        );
        assert_eq!(graph["gen_0"]["class_type"], "IrodoriTTSGenerate");
        assert_eq!(graph["gen_0"]["inputs"]["mode"], "text_caption");
        assert_eq!(graph["gen_0"]["inputs"]["text"], "いろどり");
        assert_eq!(graph["gen_0"]["inputs"]["caption"], "低い声");
        assert_eq!(graph["gen_0"]["inputs"]["seed"], 42);
        assert_eq!(graph["gen_1"]["inputs"]["seed"], 43);
        assert_eq!(graph["gen_0"]["inputs"]["steps"], 40);
        assert_eq!(
            graph["gen_0"]["inputs"]["model_name"],
            "Irodori-TTS-v4.1-Small"
        );
        assert_eq!(graph["save_0"]["class_type"], "IrodoriTTSSaveAudio");
        assert_eq!(graph["save_0"]["inputs"]["audio"], json!(["gen_0", 0]));
        assert_eq!(graph["save_0"]["inputs"]["format"], "wav");
        assert_eq!(graph["save_1"]["inputs"]["filename_prefix"], "vd_test_02");

        // design with empty caption falls back to "text" so ComfyUI does not reject blank caption
        req.caption.clear();
        req.num_candidates = 1;
        let (graph, _) = req
            .build_comfy_workflow("いろどり", &[], 7, "vd_test")
            .unwrap();
        assert_eq!(graph["gen_0"]["inputs"]["mode"], "text");
        assert_eq!(graph["gen_0"]["inputs"]["caption"], "");

        // clone with multiple references uses IrodoriTTSLoadReferenceAudios in order
        req.mode = "clone".into();
        req.caption = "無視される".into();
        let refs = vec!["ref_b.m4a".to_owned(), "ref_a.wav".to_owned()];
        let (graph, _) = req
            .build_comfy_workflow("似せます", &refs, 99, "vd_ref")
            .unwrap();
        assert_eq!(
            graph["ref_load"]["class_type"],
            "IrodoriTTSLoadReferenceAudios"
        );
        assert_eq!(
            graph["ref_load"]["inputs"]["files"],
            json!({"__value__": ["ref_b.m4a", "ref_a.wav"]})
        );
        assert_eq!(graph["gen_0"]["inputs"]["mode"], "text_reference");
        assert_eq!(graph["gen_0"]["inputs"]["caption"], "");
        assert_eq!(
            graph["gen_0"]["inputs"]["reference_audio"],
            json!(["ref_load", 0])
        );

        // both with caption -> text_caption_reference
        req.mode = "both".into();
        req.caption = "明るく".into();
        let (graph, _) = req
            .build_comfy_workflow("両方", &refs, 10, "vd_both")
            .unwrap();
        assert_eq!(graph["gen_0"]["inputs"]["mode"], "text_caption_reference");
        assert_eq!(graph["gen_0"]["inputs"]["caption"], "明るく");

        // both without caption -> text_reference
        req.caption = "  ".into();
        let (graph, _) = req
            .build_comfy_workflow("参照のみ", &refs, 10, "vd_both")
            .unwrap();
        assert_eq!(graph["gen_0"]["inputs"]["mode"], "text_reference");

        // auto ignores references and caption
        req.mode = "auto".into();
        req.caption = "無視".into();
        let (graph, _) = req
            .build_comfy_workflow("おまかせ", &refs, 10, "vd_auto")
            .unwrap();
        assert_eq!(graph["gen_0"]["inputs"]["mode"], "text");
        assert_eq!(graph["gen_0"]["inputs"]["caption"], "");
        assert!(graph.get("ref_load").is_none(), "auto mode omits ref_load");
    }

    #[test]
    fn blank_steps_take_the_model_default_and_comfy_model_names_strip_owner() {
        let mut req = request();
        let (g, _) = req.build_comfy_workflow("a", &[], 1, "p").unwrap();
        assert_eq!(g["gen_0"]["inputs"]["steps"], 40);
        assert_eq!(g["gen_0"]["inputs"]["model_name"], "Irodori-TTS-v4.1-Small");

        req.model = "Aratako/Irodori-TTS-v4.1-Small-MF".into();
        let (g, _) = req.build_comfy_workflow("a", &[], 1, "p").unwrap();
        assert_eq!(g["gen_0"]["inputs"]["steps"], 4);
        assert_eq!(
            g["gen_0"]["inputs"]["model_name"],
            "Irodori-TTS-v4.1-Small-MF"
        );

        req.num_steps = Some(8);
        let (g, _) = req.build_comfy_workflow("a", &[], 1, "p").unwrap();
        assert_eq!(g["gen_0"]["inputs"]["steps"], 8);

        assert_eq!(
            comfy_model_name("phasefield-audio/Irodori-TTS-v4.1-Anime"),
            "Irodori-TTS-v4.1-Anime"
        );
        assert_eq!(
            comfy_model_name("Aratako/Irodori-TTS-v4-Large-Quantized/int8-weight-only"),
            "Irodori-TTS-v4-Large-Quantized/int8-weight-only"
        );
    }

    #[test]
    fn seed_and_seconds_parsing_validates_inputs() {
        assert_eq!(parse_seed("", 123), Ok(123));
        assert_eq!(parse_seed(" 42 ", 123), Ok(42));
        assert!(parse_seed("-1", 123).is_err(), "negative seed rejected");
        assert!(parse_seed("abc", 123).is_err(), "non-numeric seed rejected");

        assert_eq!(parse_seconds(""), Ok(0.0));
        assert_eq!(parse_seconds(" 5.5 "), Ok(5.5));
        assert!(parse_seconds("-1").is_err(), "negative seconds rejected");
        assert!(parse_seconds("31").is_err(), "seconds > 30 rejected");
        assert!(parse_seconds("NaN").is_err(), "NaN seconds rejected");
    }

    #[test]
    fn default_emoji_groups_cover_all_five_categories() {
        let groups = default_emoji_groups();
        let titles: Vec<_> = groups
            .iter()
            .map(|g| g["title"].as_str().unwrap())
            .collect();
        assert_eq!(
            titles,
            [
                "ポジティブ",
                "ネガティブ",
                "その他の感情",
                "話し方・演出",
                "息・口などの音",
            ]
        );
        let total: usize = groups
            .iter()
            .map(|g| g["items"].as_array().unwrap().len())
            .sum();
        assert_eq!(total, EMOJI_PALETTE.len());
    }

    #[test]
    fn every_model_has_one_entry_and_meanflow_runs_four_steps() {
        let ids: std::collections::HashSet<_> = MODELS.iter().map(|m| m.id).collect();
        assert_eq!(ids.len(), MODELS.len());
        let mf = find_model("Aratako/Irodori-TTS-v4.1-Small-MF").unwrap();
        assert!(mf.meanflow && mf.steps == 4);
        assert!(find_model("nobody/model").is_none());
    }

    #[test]
    fn quantized_models_resolve_to_bf16_on_capable_cuda_only() {
        let int8 = find_model("Aratako/Irodori-TTS-v4-Large-Quantized/int8-weight-only").unwrap();
        let int4 = find_model("Aratako/Irodori-TTS-v4-Large-Quantized/int4-weight-only").unwrap();
        let large = find_model("Aratako/Irodori-TTS-v4-Large").unwrap();
        let rt = runtime();
        assert_eq!(
            resolve_model_precision(int8, "cuda", "fp32", &rt),
            Ok("bf16".into())
        );
        assert_eq!(
            resolve_model_precision(int4, "cuda", "fp32", &rt),
            Ok("bf16".into())
        );
        assert_eq!(
            resolve_model_precision(large, "cpu", "fp32", &rt),
            Ok("fp32".into()),
            "unquantized models keep the request"
        );
        assert!(resolve_model_precision(int8, "cpu", "fp32", &rt).is_err());

        let turing = Runtime {
            cuda_capability: Some((7, 5)),
            ..runtime()
        };
        assert_eq!(
            resolve_model_precision(int8, "cuda", "fp32", &turing),
            Ok("bf16".into())
        );
        assert!(resolve_model_precision(int4, "cuda", "fp32", &turing).is_err());
        let unknown = Runtime {
            cuda_capability: None,
            ..runtime()
        };
        assert!(resolve_model_precision(int4, "cuda", "fp32", &unknown).is_err());

        let no_bf16 = Runtime {
            precisions: [("cuda".into(), vec!["fp32".into()])].into_iter().collect(),
            ..runtime()
        };
        assert!(resolve_model_precision(int8, "cuda", "fp32", &no_bf16).is_err());
        let cpu_only = Runtime {
            devices: vec!["cpu".into()],
            precisions: [("cpu".into(), vec!["fp32".into()])].into_iter().collect(),
            max_candidates: 32,
            cuda_capability: None,
        };
        assert!(resolve_model_precision(int8, "cpu", "fp32", &cpu_only).is_err());
    }

    #[test]
    fn validation_settles_the_quantized_precision() {
        let mut req = request();
        req.model = "Aratako/Irodori-TTS-v4-Large-Quantized/int8-weight-only".into();
        req.model_device = "cuda".into();
        req.model_precision = "fp32".into();
        assert_eq!(req.validate(&runtime(), 0), Ok(()));
        assert_eq!(req.model_precision, "bf16");
    }

    #[test]
    fn a_voice_sets_model_style_and_mode() {
        let mut req = request();
        req.reference_ids = vec![1];
        req.voiced_by("Aratako/Irodori-TTS-v4.1-Small-MF", "明るく");
        assert_eq!(
            (req.model.as_str(), req.caption.as_str(), req.mode.as_str()),
            ("Aratako/Irodori-TTS-v4.1-Small-MF", "明るく", "both")
        );
        assert!(req.reference_ids.is_empty());
        req.voiced_by("Aratako/Irodori-TTS-v4.1-Small", " ");
        assert_eq!(req.mode, "clone");
    }

    #[test]
    fn voice_names_are_trimmed_single_line_and_limited() {
        assert_eq!(voice_name("  ずんだ  "), Ok("ずんだ".to_owned()));
        assert_eq!(voice_name(&"あ".repeat(80)), Ok("あ".repeat(80)));
        for bad in ["", "   ", "a\nb", "a\tb", &"あ".repeat(81)] {
            assert!(voice_name(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn bf16_becomes_the_first_precision_where_offered() {
        let mut rt = runtime();
        prefer_bf16(&mut rt);
        assert_eq!(rt.precisions["cuda"], ["bf16", "fp32"]);
        assert_eq!(rt.precisions["cpu"], ["fp32"]);
    }

    #[test]
    fn blank_devices_and_precisions_take_the_runtime_defaults() {
        let mut rt = runtime();
        prefer_bf16(&mut rt);
        let mut blank = request();
        assert_eq!(blank.validate(&rt, 0), Ok(()));
        assert_eq!(
            (
                blank.model_device.as_str(),
                blank.model_precision.as_str(),
                blank.codec_device.as_str(),
                blank.codec_precision.as_str()
            ),
            ("cuda", "bf16", "cuda", "bf16")
        );
        let mut explicit = GenerateRequest {
            model_device: "cpu".into(),
            codec_precision: "fp32".into(),
            ..request()
        };
        assert_eq!(explicit.validate(&rt, 0), Ok(()));
        assert_eq!(
            explicit.model_precision, "fp32",
            "precision follows the chosen device"
        );
        assert_eq!(explicit.codec_device, "cuda");
        assert_eq!(explicit.codec_precision, "fp32");
    }

    #[test]
    fn error_messages_follow_the_gradio_version() {
        assert!(
            error_message("RuntimeError", "CUDA out of memory. Tried")
                .starts_with("GPUメモリが不足")
        );
        assert!(error_message("OSError", "Connection reset by peer").starts_with("モデルの取得"));
        assert!(error_message("ValueError", "seed must be an integer").starts_with("入力値を確認"));
        assert!(error_message("RuntimeError", "boom").starts_with("生成できませんでした"));
    }

    #[test]
    fn emoji_groups_follow_the_categories_and_keep_leftovers() {
        let items = vec![
            json!({"emoji": "🥱", "label": "あくび", "description": ""}),
            json!({"emoji": "😊", "label": "楽しげ", "description": ""}),
            json!({"emoji": "🆕", "label": "新顔", "description": ""}),
        ];
        let groups = emoji_groups(&items);
        let titles: Vec<_> = groups
            .iter()
            .map(|g| g["title"].as_str().unwrap())
            .collect();
        assert_eq!(titles, ["ポジティブ", "息・口などの音", "その他"]);
        assert_eq!(groups[0]["items"][0]["label"], "楽しげ");
        assert_eq!(groups[2]["items"][0]["emoji"], "🆕");
    }
}
