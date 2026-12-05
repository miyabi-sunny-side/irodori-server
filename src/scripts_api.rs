//! HTTP handlers for per-label multiple scripts integrated with jobs & takes.

use std::{collections::HashMap, path::PathBuf};

use axum::{
    Json,
    extract::{Path as UrlPath, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ApiResult, AppError, AppState, audio,
    backend::{ENGINE_IRODORI, MioLlmParams},
    db::{JobRecord, TakeRecord, Voice},
    db_queue::{NewJob, NewTake},
    generation::MODELS,
    queue_api::TakeTargetInput,
    script::{self, Card, Script},
};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ListScriptsQuery {
    label: Option<String>,
}

pub async fn list_scripts(
    State(state): State<AppState>,
    Query(query): Query<ListScriptsQuery>,
) -> ApiResult<Json<Value>> {
    let label = query
        .label
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all");
    let scripts = state.db().list_scripts(label)?;
    Ok(Json(json!({"scripts": scripts})))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CreateScriptInput {
    label_id: Option<String>,
    title: Option<String>,
    copy_from: Option<String>,
}

pub async fn create_script(
    State(state): State<AppState>,
    Json(input): Json<CreateScriptInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let label_id = input
        .label_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_owned();
    let db = state.db();
    if !db.label_exists(&label_id)? {
        return Err(AppError::bad("指定されたラベルが見つかりません。"));
    }
    let (title, doc) = if let Some(src_id) = input.copy_from.as_deref().filter(|s| !s.is_empty()) {
        let src = db.get_script_by_id(src_id)?.ok_or_else(|| {
            AppError::new(StatusCode::NOT_FOUND, "複製元の台本が見つかりません。")
        })?;
        let mut parsed: Script = serde_json::from_str(&src.doc).unwrap_or_default();
        for card in &mut parsed.cards {
            card.id = uuid::Uuid::new_v4().simple().to_string();
        }
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("{} (コピー)", src.title), str::to_owned);
        (
            title,
            serde_json::to_string(&parsed).map_err(AppError::internal)?,
        )
    } else {
        let title = input
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("無題の台本")
            .to_owned();
        let initial = Script {
            cards: vec![Card {
                id: uuid::Uuid::new_v4().simple().to_string(),
                ..Card::default()
            }],
            ..Script::default()
        };
        (
            title,
            serde_json::to_string(&initial).map_err(AppError::internal)?,
        )
    };
    let created = db.create_script(&label_id, &title, &doc)?;
    drop(db);
    let payload = build_script_response(&state, &created.id)?;
    Ok((StatusCode::CREATED, Json(payload)))
}

pub async fn get_script(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Json<Value>> {
    build_script_response(&state, &id).map(Json)
}

#[derive(Deserialize)]
pub struct PutScriptInput {
    revision: i64,
    #[serde(default)]
    title: Option<String>,
    script: Script,
}

pub async fn put_script(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(mut input): Json<PutScriptInput>,
) -> ApiResult<Json<Value>> {
    input.script.validate().map_err(AppError::bad)?;
    let title = input
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let doc = serde_json::to_string(&input.script).map_err(AppError::internal)?;
    let updated = state.db().update_script(&id, input.revision, title, &doc)?;
    if updated.is_none() {
        if state.db().get_script_by_id(&id)?.is_none() {
            return Err(AppError::new(
                StatusCode::NOT_FOUND,
                "台本が見つかりません。",
            ));
        }
        return Err(AppError::new(
            StatusCode::CONFLICT,
            "台本が別の画面で更新されています。読み直してください。",
        ));
    }
    build_script_response(&state, &id).map(Json)
}

pub async fn delete_script(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<StatusCode> {
    if state.db().delete_script(&id)? {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(AppError::new(
            StatusCode::NOT_FOUND,
            "台本が見つかりません。",
        ))
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct GenerateScriptCardsInput {
    /// When empty, queues all empty/stale/failed cards.
    card_ids: Vec<String>,
    count: Option<u32>,
    targets: Vec<TakeTargetInput>,
}

pub async fn generate_script_cards(
    State(state): State<AppState>,
    UrlPath(script_id): UrlPath<String>,
    Json(input): Json<GenerateScriptCardsInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (stored, parsed, voices, dictionary, links) = {
        let db = state.db();
        let stored = db
            .get_script_by_id(&script_id)?
            .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "台本が見つかりません。"))?;
        let parsed: Script = serde_json::from_str(&stored.doc).map_err(AppError::internal)?;
        let voices: HashMap<i64, Voice> = db.voices()?.into_iter().map(|v| (v.id, v)).collect();
        let dictionary = db.dictionary()?;
        let links = db.script_card_jobs(&script_id)?;
        (stored, parsed, voices, dictionary, links)
    };

    let selected: Vec<&Card> = if input.card_ids.is_empty() {
        parsed.cards.iter().collect()
    } else {
        parsed
            .cards
            .iter()
            .filter(|c| input.card_ids.iter().any(|id| id == &c.id))
            .collect()
    };

    let mut queued_cards = Vec::new();
    for card in selected {
        if card.text.trim().is_empty() {
            continue;
        }
        let sig = card_signature(&parsed, card, &voices, &dictionary);
        if input.card_ids.is_empty()
            && let Some(link) = links.get(&card.id)
            && link.signature == sig
            && let Some(job) = state.db().job(&link.job_id)?
            && adopted_or_latest_done(&job).is_some()
        {
            continue;
        }
        let takes = build_card_takes(card, &voices, input.count.unwrap_or(1), &input.targets)?;
        let new_job = build_card_job(&stored.label_id, &parsed, card, &voices);
        let created = state.db().create_job(&new_job, &takes)?;
        state
            .db()
            .set_script_card_job(&script_id, &card.id, &created.id, &sig)?;
        queued_cards.push(card.id.clone());
    }

    if !queued_cards.is_empty() {
        state.queue().wake();
    }
    let body = build_script_response(&state, &script_id)?;
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({"queued": queued_cards, "state": body})),
    ))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CardTakesInput {
    count: Option<u32>,
    engine: Option<String>,
    model: Option<String>,
    preset_id: Option<String>,
    seed: Option<String>,
    llm: Option<MioLlmParams>,
    targets: Vec<TakeTargetInput>,
}

pub async fn add_card_takes(
    State(state): State<AppState>,
    UrlPath((script_id, card_id)): UrlPath<(String, String)>,
    Json(input): Json<CardTakesInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (stored, parsed, voices, dictionary, existing_link) = {
        let db = state.db();
        let stored = db
            .get_script_by_id(&script_id)?
            .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "台本が見つかりません。"))?;
        let parsed: Script = serde_json::from_str(&stored.doc).map_err(AppError::internal)?;
        let voices: HashMap<i64, Voice> = db.voices()?.into_iter().map(|v| (v.id, v)).collect();
        let dictionary = db.dictionary()?;
        let links = db.script_card_jobs(&script_id)?;
        (
            stored,
            parsed,
            voices,
            dictionary,
            links.get(&card_id).cloned(),
        )
    };
    let card = parsed
        .cards
        .iter()
        .find(|c| c.id == card_id)
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "セリフカードが見つかりません。"))?;
    if card.text.trim().is_empty() {
        return Err(AppError::bad("読み上げる文章を入力してください。"));
    }

    let targets = if input.targets.is_empty()
        && (input.engine.is_some()
            || input.model.is_some()
            || input.preset_id.is_some()
            || input.seed.is_some()
            || input.llm.is_some())
    {
        vec![TakeTargetInput {
            engine: input.engine,
            model: input.model,
            preset_id: input.preset_id,
            count: input.count,
            seed: input.seed,
            llm: input.llm,
        }]
    } else {
        input.targets
    };
    let takes = build_card_takes(card, &voices, input.count.unwrap_or(1), &targets)?;
    let sig = card_signature(&parsed, card, &voices, &dictionary);

    let job = if let Some(link) = existing_link.filter(|l| l.signature == sig)
        && let Some(updated) = state.db().append_takes(&link.job_id, &takes)?
    {
        updated
    } else {
        let new_job = build_card_job(&stored.label_id, &parsed, card, &voices);
        let created = state.db().create_job(&new_job, &takes)?;
        state
            .db()
            .set_script_card_job(&script_id, &card.id, &created.id, &sig)?;
        created
    };
    state.queue().wake();
    Ok((StatusCode::ACCEPTED, Json(json!({"job": job}))))
}

#[derive(Deserialize)]
pub struct CardAdoptInput {
    take_id: Option<String>,
}

pub async fn adopt_card_take(
    State(state): State<AppState>,
    UrlPath((script_id, card_id)): UrlPath<(String, String)>,
    Json(input): Json<CardAdoptInput>,
) -> ApiResult<Json<Value>> {
    let links = state.db().script_card_jobs(&script_id)?;
    let link = links.get(&card_id).ok_or_else(|| {
        AppError::new(
            StatusCode::NOT_FOUND,
            "カードの生成ジョブが見つかりません。",
        )
    })?;
    let job = state
        .db()
        .adopt_take(&link.job_id, input.take_id.as_deref())?
        .ok_or_else(|| AppError::bad("採用できる完了済みテイクが見つかりません。"))?;
    Ok(Json(json!({"job": job})))
}

pub async fn settle_card_takes(
    State(state): State<AppState>,
    UrlPath((script_id, card_id)): UrlPath<(String, String)>,
) -> ApiResult<Json<Value>> {
    let links = state.db().script_card_jobs(&script_id)?;
    let link = links.get(&card_id).ok_or_else(|| {
        AppError::new(
            StatusCode::NOT_FOUND,
            "カードの生成ジョブが見つかりません。",
        )
    })?;
    let (removed, paths) = state
        .db()
        .settle_job(&link.job_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))?;
    for path in &paths {
        crate::remove_recorded(&state, path).await?;
    }
    let job = state.db().job(&link.job_id)?;
    Ok(Json(json!({"removed": removed, "job": job})))
}

pub async fn script_playlist(
    State(state): State<AppState>,
    UrlPath(script_id): UrlPath<String>,
) -> ApiResult<Json<Value>> {
    let items = resolved_adopted_cards(&state, &script_id)?;
    let tracks: Vec<Value> = items
        .into_iter()
        .map(|item| {
            json!({
                "card_id": item.card_id,
                "take_id": item.take_id,
                "generation_id": item.generation_id,
                "audio_url": format!("/api/generations/{}/audio", item.generation_id),
                "text": item.text,
            })
        })
        .collect();
    Ok(Json(json!({"tracks": tracks})))
}

#[derive(Deserialize)]
pub struct ExportQuery {
    kind: String,
}

pub async fn export_script(
    State(state): State<AppState>,
    UrlPath(script_id): UrlPath<String>,
    Query(query): Query<ExportQuery>,
) -> ApiResult<Response> {
    let (parsed, voices) = {
        let db = state.db();
        let stored = db
            .get_script_by_id(&script_id)?
            .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "台本が見つかりません。"))?;
        let parsed: Script = serde_json::from_str(&stored.doc).map_err(AppError::internal)?;
        let voices: HashMap<i64, String> =
            db.voices()?.into_iter().map(|v| (v.id, v.name)).collect();
        (parsed, voices)
    };
    let items = resolved_adopted_cards(&state, &script_id)?;
    if items.is_empty() {
        return Err(AppError::bad("書き出せる採用済み音声がありません。"));
    }
    let sources: Vec<PathBuf> = items
        .iter()
        .map(|i| state.0.data_dir.join(&i.path))
        .collect();
    let date = chrono::Local::now().format("%Y%m%d").to_string();
    let raw_names: Vec<String> = items
        .iter()
        .enumerate()
        .map(|(idx, item)| {
            let voice_name = item
                .voice_id
                .and_then(|id| voices.get(&id))
                .map_or("無指定", String::as_str);
            script::file_name(
                &parsed.options.pattern,
                idx + 1,
                voice_name,
                &item.text,
                &date,
            )
        })
        .collect();
    let names = script::unique_names(&raw_names);
    let texts: Vec<String> = items.iter().map(|i| i.text.clone()).collect();
    let work = state
        .0
        .data_dir
        .join("tmp")
        .join(format!("export-{}", uuid::Uuid::new_v4().simple()));
    tokio::fs::create_dir_all(&work).await?;
    let result = async {
        match query.kind.as_str() {
            "wav" => {
                let target = work.join("script.wav");
                audio::join(&sources, &target).await?;
                Ok(("audio/wav", "script.wav", tokio::fs::read(&target).await?))
            }
            "zip" => {
                let target = work.join("script.zip");
                let txt = parsed.options.txt.then_some(texts.as_slice());
                crate::write_zip(&target, &names, &sources, txt)?;
                Ok((
                    "application/zip",
                    "script.zip",
                    tokio::fs::read(&target).await?,
                ))
            }
            _ => Err(std::io::Error::other("unknown export kind")),
        }
    }
    .await;
    let _ = tokio::fs::remove_dir_all(&work).await;
    let (content_type, name, body) = result.map_err(|error| {
        if matches!(query.kind.as_str(), "wav" | "zip") {
            AppError::internal(error)
        } else {
            AppError::bad("保存形式はwavかzipを指定してください。")
        }
    })?;
    Ok((
        [
            (header::CONTENT_TYPE, content_type.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        body,
    )
        .into_response())
}

// ---- Helpers ----

struct AdoptedCardAudio {
    card_id: String,
    take_id: String,
    generation_id: i64,
    path: String,
    text: String,
    voice_id: Option<i64>,
}

fn adopted_or_latest_done(job: &JobRecord) -> Option<&TakeRecord> {
    if let Some(adopted_id) = &job.adopted_take_id
        && let Some(take) = job
            .takes
            .iter()
            .find(|t| &t.id == adopted_id && t.status == "done" && t.generation_id.is_some())
    {
        return Some(take);
    }
    job.takes
        .iter()
        .rev()
        .find(|t| t.status == "done" && t.generation_id.is_some())
}

fn resolved_adopted_cards(state: &AppState, script_id: &str) -> ApiResult<Vec<AdoptedCardAudio>> {
    let db = state.db();
    let stored = db
        .get_script_by_id(script_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "台本が見つかりません。"))?;
    let parsed: Script = serde_json::from_str(&stored.doc).map_err(AppError::internal)?;
    let links = db.script_card_jobs(script_id)?;
    let mut out = Vec::new();
    for card in &parsed.cards {
        let Some(link) = links.get(&card.id) else {
            continue;
        };
        let Some(job) = db.job(&link.job_id)? else {
            continue;
        };
        let Some(take) = adopted_or_latest_done(&job) else {
            continue;
        };
        let Some(gen_id) = take.generation_id else {
            continue;
        };
        let Some(generation) = db.generation(gen_id)? else {
            continue;
        };
        out.push(AdoptedCardAudio {
            card_id: card.id.clone(),
            take_id: take.id.clone(),
            generation_id: gen_id,
            path: generation.path,
            text: card.text.clone(),
            voice_id: card.voice_id,
        });
    }
    Ok(out)
}

fn card_signature(
    parsed: &Script,
    card: &Card,
    voices: &HashMap<i64, Voice>,
    dictionary: &[(String, String)],
) -> String {
    let text = if parsed.dictionary_enabled {
        crate::dictionary::apply(&card.text, dictionary)
    } else {
        card.text.clone()
    };
    let voice = card.voice_id.and_then(|id| voices.get(&id));
    json!({
        "text": text,
        "voice_id": card.voice_id,
        "voice_engine": voice.map(|v| v.engine.as_str()),
        "voice_model": voice.map(|v| v.model.as_str()),
        "engine": card.engine,
        "model": card.model,
        "preset_id": card.preset_id,
        "caption": card.caption,
        "speed": card.speed,
        "silence": card.silence,
    })
    .to_string()
}

fn build_card_job(
    label_id: &str,
    parsed: &Script,
    card: &Card,
    voices: &HashMap<i64, Voice>,
) -> NewJob {
    let voice = card.voice_id.and_then(|id| voices.get(&id));
    NewJob {
        id: format!("job-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
        label_id: label_id.to_owned(),
        text: card.text.clone(),
        voice_id: card.voice_id,
        character: voice.map(|v| v.name.clone()),
        mode: "design".to_owned(),
        caption: card
            .caption
            .clone()
            .or_else(|| voice.map(|v| v.caption.clone()))
            .unwrap_or_default(),
        reference_ids: Vec::new(),
        source_generation_id: None,
        dictionary_enabled: parsed.dictionary_enabled,
        speed: card.speed,
        silence: card.silence,
        base_params: serde_json::to_value(&parsed.settings).unwrap_or_else(|_| json!({})),
    }
}

fn build_card_takes(
    card: &Card,
    voices: &HashMap<i64, Voice>,
    count: u32,
    targets: &[TakeTargetInput],
) -> ApiResult<Vec<NewTake>> {
    let voice = card.voice_id.and_then(|id| voices.get(&id));
    let default_engine = card
        .engine
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| voice.map(|v| v.engine.as_str()))
        .unwrap_or(ENGINE_IRODORI);
    let default_model = card
        .model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| voice.map(|v| v.model.as_str()).filter(|s| !s.is_empty()))
        .unwrap_or_else(|| {
            if default_engine == ENGINE_IRODORI {
                MODELS[0].id
            } else {
                ""
            }
        });
    let default_preset = card
        .preset_id
        .as_deref()
        .or_else(|| voice.map(|v| v.preset_id.as_str()))
        .unwrap_or("");

    let mut out = Vec::new();
    if targets.is_empty() {
        for _ in 0..count.clamp(1, 16) {
            out.push(NewTake {
                id: format!("tk-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                engine: default_engine.to_owned(),
                model: default_model.to_owned(),
                preset_id: default_preset.to_owned(),
                seed: None,
                params: json!({}),
            });
        }
        return Ok(out);
    }
    for target in targets {
        let engine = target
            .engine
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_engine);
        let model = target
            .model
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(default_model);
        let preset_id = target.preset_id.as_deref().unwrap_or(default_preset);
        for _ in 0..target.count.unwrap_or(1).clamp(1, 16) {
            let mut params = json!({});
            if let Some(llm) = &target.llm {
                params["llm"] = serde_json::to_value(llm).unwrap_or_else(|_| json!({}));
            }
            out.push(NewTake {
                id: format!("tk-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                engine: engine.to_owned(),
                model: model.to_owned(),
                preset_id: preset_id.to_owned(),
                seed: target.seed.clone(),
                params,
            });
        }
    }
    if out.len() > 32 {
        return Err(AppError::bad("1回の投入は32テイクまでです。"));
    }
    Ok(out)
}

fn build_script_response(state: &AppState, script_id: &str) -> ApiResult<Value> {
    let db = state.db();
    let stored = db
        .get_script_by_id(script_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "台本が見つかりません。"))?;
    let parsed: Script = serde_json::from_str(&stored.doc).map_err(AppError::internal)?;
    let voices: HashMap<i64, Voice> = db.voices()?.into_iter().map(|v| (v.id, v)).collect();
    let dictionary = db.dictionary()?;
    let links = db.script_card_jobs(script_id)?;

    let mut card_states = Vec::with_capacity(parsed.cards.len());
    for card in &parsed.cards {
        let sig = card_signature(&parsed, card, &voices, &dictionary);
        let link = links.get(&card.id);
        let job = match link {
            Some(l) => db.job(&l.job_id)?,
            None => None,
        };
        let adopted = job.as_ref().and_then(adopted_or_latest_done);
        let is_stale = link.is_some_and(|l| l.signature != sig);
        let status = if card.text.trim().is_empty() {
            "empty"
        } else if let Some(j) = &job {
            if j.takes.iter().any(|t| t.status == "running") {
                "running"
            } else if j.takes.iter().any(|t| t.status == "queued") {
                "queued"
            } else if adopted.is_some() {
                if is_stale { "stale" } else { "done" }
            } else if j.takes.iter().any(|t| t.status == "failed") {
                "failed"
            } else {
                "idle"
            }
        } else {
            "idle"
        };
        card_states.push(json!({
            "id": card.id,
            "status": status,
            "stale": is_stale,
            "adopted_take_id": adopted.map(|t| t.id.as_str()),
            "generation_id": adopted.and_then(|t| t.generation_id),
            "audio_url": adopted.and_then(|t| t.audio_url.as_deref()),
            "job": job,
        }));
    }

    Ok(json!({
        "id": stored.id,
        "label_id": stored.label_id,
        "title": stored.title,
        "revision": stored.revision,
        "created_at": stored.created_at,
        "updated_at": stored.updated_at,
        "script": parsed,
        "cards": card_states,
    }))
}
