//! HTTP handlers for labels, async jobs & multi-takes, and queue hold (`/api/hold`).

use axum::{
    Json,
    extract::{Path as UrlPath, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    ApiResult, AppError, AppState,
    backend::{ENGINE_IRODORI, ENGINE_MIO_TTS, MioLlmParams},
    db::{JobRecord, Label, TakeRecord},
    db_queue::{DeleteLabelError, NewJob, NewTake},
    generation::MODELS,
    queue,
};

// ---- Labels ----

pub async fn list_labels(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(json!({"labels": state.db().labels()?})))
}

#[derive(Deserialize)]
pub struct LabelInput {
    name: String,
}

fn validate_label_name(raw: &str) -> ApiResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad("ラベル名を入力してください。"));
    }
    if trimmed.chars().count() > 60 {
        return Err(AppError::bad("ラベル名は60文字までです。"));
    }
    Ok(trimmed.to_owned())
}

pub async fn create_label(
    State(state): State<AppState>,
    Json(input): Json<LabelInput>,
) -> ApiResult<(StatusCode, Json<Label>)> {
    let name = validate_label_name(&input.name)?;
    let label = state.db().create_label(&name)?;
    Ok((StatusCode::CREATED, Json(label)))
}

pub async fn rename_label(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
    Json(input): Json<LabelInput>,
) -> ApiResult<Json<Label>> {
    let name = validate_label_name(&input.name)?;
    let label = state
        .db()
        .rename_label(&id, &name)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ラベルが見つかりません。"))?;
    Ok(Json(label))
}

#[derive(Deserialize)]
pub struct ReorderLabelsInput {
    ids: Vec<String>,
}

pub async fn reorder_labels(
    State(state): State<AppState>,
    Json(input): Json<ReorderLabelsInput>,
) -> ApiResult<Json<Value>> {
    let labels = state.db().reorder_labels(&input.ids)?;
    Ok(Json(json!({"labels": labels})))
}

pub async fn delete_label(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<StatusCode> {
    match state.db().delete_label(&id)? {
        Ok(()) => Ok(StatusCode::NO_CONTENT),
        Err(DeleteLabelError::Protected) => Err(AppError::bad("既定ラベルは削除できません。")),
        Err(DeleteLabelError::NotFound) => Err(AppError::new(
            StatusCode::NOT_FOUND,
            "ラベルが見つかりません。",
        )),
        Err(DeleteLabelError::NotEmpty) => Err(AppError::new(
            StatusCode::CONFLICT,
            "ジョブまたは台本が残っているラベルは削除できません。",
        )),
    }
}

// ---- Jobs & Multi-takes ----

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct JobsQuery {
    label: Option<String>,
}

pub async fn list_jobs(
    State(state): State<AppState>,
    Query(query): Query<JobsQuery>,
) -> ApiResult<Json<Value>> {
    let label = query
        .label
        .as_deref()
        .filter(|s| !s.is_empty() && *s != "all");
    let jobs = state.db().jobs(label)?;
    Ok(Json(json!({"jobs": jobs})))
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct TakeTargetInput {
    pub engine: Option<String>,
    pub model: Option<String>,
    pub preset_id: Option<String>,
    pub count: Option<u32>,
    pub seed: Option<String>,
    pub llm: Option<MioLlmParams>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct CreateJobInput {
    pub label_id: Option<String>,
    pub text: String,
    pub voice_id: Option<i64>,
    pub engine: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub caption: Option<String>,
    pub preset_id: Option<String>,
    pub reference_ids: Vec<i64>,
    pub source_generation_id: Option<i64>,
    pub dictionary_enabled: Option<bool>,
    pub speed: Option<f64>,
    pub silence: Option<f64>,
    pub count: Option<u32>,
    pub seed: Option<String>,
    pub llm: Option<MioLlmParams>,
    pub base_params: Option<Value>,
    /// Optional explicit multi-model / multi-engine targets for cross-model comparison.
    pub targets: Vec<TakeTargetInput>,
}

fn expand_targets(
    targets: &[TakeTargetInput],
    default_engine: &str,
    default_model: &str,
    default_preset: &str,
    default_count: u32,
    default_seed: Option<&str>,
    default_llm: Option<&MioLlmParams>,
) -> ApiResult<Vec<NewTake>> {
    let mut out = Vec::new();
    if targets.is_empty() {
        let count = default_count.clamp(1, 16);
        for _ in 0..count {
            let mut params = json!({});
            if let Some(llm) = default_llm {
                params["llm"] = serde_json::to_value(llm).unwrap_or_else(|_| json!({}));
            }
            out.push(NewTake {
                id: format!("tk-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                engine: default_engine.to_owned(),
                model: default_model.to_owned(),
                preset_id: default_preset.to_owned(),
                seed: default_seed
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
                params,
            });
        }
        return Ok(out);
    }

    for target in targets {
        let engine = target
            .engine
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_engine);
        if engine != ENGINE_IRODORI && engine != ENGINE_MIO_TTS {
            return Err(AppError::bad(format!("未対応のエンジンです: {engine}")));
        }
        let model = target
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || {
                    if engine == ENGINE_IRODORI {
                        MODELS[0].id.to_owned()
                    } else {
                        String::new()
                    }
                },
                str::to_owned,
            );
        let preset_id = target
            .preset_id
            .as_deref()
            .map_or(default_preset, str::trim)
            .to_owned();
        let count = target.count.unwrap_or(1).clamp(1, 16);
        for _ in 0..count {
            let mut params = json!({});
            if let Some(llm) = target.llm.as_ref().or(default_llm) {
                params["llm"] = serde_json::to_value(llm).unwrap_or_else(|_| json!({}));
            }
            out.push(NewTake {
                id: format!("tk-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]),
                engine: engine.to_owned(),
                model: model.clone(),
                preset_id: preset_id.clone(),
                seed: target
                    .seed
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned),
                params,
            });
        }
    }
    if out.len() > 32 {
        return Err(AppError::bad("1回の投入は32テイクまでです。"));
    }
    Ok(out)
}

pub async fn create_job(
    State(state): State<AppState>,
    Json(input): Json<CreateJobInput>,
) -> ApiResult<(StatusCode, Json<JobRecord>)> {
    if input.text.trim().is_empty() {
        return Err(AppError::bad("読み上げる文章を入力してください。"));
    }
    let label_id = input
        .label_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("default")
        .to_owned();

    let (default_engine, default_model, default_preset, character, caption) = {
        let db = state.db();
        if !db.label_exists(&label_id)? {
            return Err(AppError::bad("指定されたラベルが見つかりません。"));
        }
        if let Some(vid) = input.voice_id {
            let voice = db
                .voice(vid)?
                .ok_or_else(|| AppError::bad("話者が見つかりません。"))?;
            let engine = input.engine.clone().unwrap_or(voice.engine);
            let model = input
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(voice.model);
            let preset = input
                .preset_id
                .clone()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or(voice.preset_id);
            let cap = input.caption.clone().unwrap_or(voice.caption);
            (engine, model, preset, Some(voice.name), cap)
        } else {
            let engine = input
                .engine
                .clone()
                .filter(|e| !e.trim().is_empty())
                .unwrap_or_else(|| ENGINE_IRODORI.to_owned());
            let model = input
                .model
                .clone()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or_else(|| {
                    if engine == ENGINE_IRODORI {
                        MODELS[0].id.to_owned()
                    } else {
                        String::new()
                    }
                });
            let preset = input.preset_id.clone().unwrap_or_default();
            (
                engine,
                model,
                preset,
                None,
                input.caption.clone().unwrap_or_default(),
            )
        }
    };

    let takes = expand_targets(
        &input.targets,
        &default_engine,
        &default_model,
        &default_preset,
        input.count.unwrap_or(1),
        input.seed.as_deref(),
        input.llm.as_ref(),
    )?;

    let job_id = format!("job-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let new_job = NewJob {
        id: job_id,
        label_id,
        text: input.text,
        voice_id: input.voice_id,
        character,
        mode: input.mode.unwrap_or_else(|| "design".to_owned()),
        caption,
        reference_ids: input.reference_ids,
        source_generation_id: input.source_generation_id,
        dictionary_enabled: input.dictionary_enabled.unwrap_or(true),
        speed: input.speed.unwrap_or(1.0),
        silence: input.silence.unwrap_or(0.0),
        base_params: input.base_params.unwrap_or_else(|| json!({})),
    };

    let created = state.db().create_job(&new_job, &takes)?;
    state.queue().wake();
    Ok((StatusCode::ACCEPTED, Json(created)))
}

pub async fn get_job(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<Json<JobRecord>> {
    state
        .db()
        .job(&id)?
        .map(Json)
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))
}

pub async fn delete_job(
    State(state): State<AppState>,
    UrlPath(id): UrlPath<String>,
) -> ApiResult<StatusCode> {
    let paths = state
        .db()
        .delete_job(&id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))?;
    for path in &paths {
        crate::remove_recorded(&state, path).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct AddTakesInput {
    pub count: Option<u32>,
    pub engine: Option<String>,
    pub model: Option<String>,
    pub preset_id: Option<String>,
    pub seed: Option<String>,
    pub llm: Option<MioLlmParams>,
    pub targets: Vec<TakeTargetInput>,
}

pub async fn add_takes(
    State(state): State<AppState>,
    UrlPath(job_id): UrlPath<String>,
    Json(input): Json<AddTakesInput>,
) -> ApiResult<(StatusCode, Json<JobRecord>)> {
    let existing = state
        .db()
        .job(&job_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))?;
    let last = existing.takes.last();
    let default_engine = input
        .engine
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| last.map(|t| t.engine.as_str()))
        .unwrap_or(ENGINE_IRODORI);
    let default_model = input
        .model
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| last.map(|t| t.model.as_str()))
        .unwrap_or("");
    let default_preset = input
        .preset_id
        .as_deref()
        .or_else(|| last.map(|t| t.preset_id.as_str()))
        .unwrap_or("");

    let takes = expand_targets(
        &input.targets,
        default_engine,
        default_model,
        default_preset,
        input.count.unwrap_or(1),
        input.seed.as_deref(),
        input.llm.as_ref(),
    )?;
    let updated = state
        .db()
        .append_takes(&job_id, &takes)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))?;
    state.queue().wake();
    Ok((StatusCode::ACCEPTED, Json(updated)))
}

#[derive(Deserialize)]
pub struct AdoptInput {
    take_id: Option<String>,
}

pub async fn adopt_take(
    State(state): State<AppState>,
    UrlPath(job_id): UrlPath<String>,
    Json(input): Json<AdoptInput>,
) -> ApiResult<Json<JobRecord>> {
    state
        .db()
        .adopt_take(&job_id, input.take_id.as_deref())?
        .map(Json)
        .ok_or_else(|| AppError::bad("採用できる完了済みテイクが見つかりません。"))
}

pub async fn settle_job(
    State(state): State<AppState>,
    UrlPath(job_id): UrlPath<String>,
) -> ApiResult<Json<Value>> {
    let (removed, paths) = state
        .db()
        .settle_job(&job_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))?;
    for path in &paths {
        crate::remove_recorded(&state, path).await?;
    }
    let job = state
        .db()
        .job(&job_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "ジョブが見つかりません。"))?;
    Ok(Json(json!({"removed": removed, "job": job})))
}

pub async fn cancel_take(
    State(state): State<AppState>,
    UrlPath(take_id): UrlPath<String>,
) -> ApiResult<Json<TakeRecord>> {
    let take = state
        .db()
        .take(&take_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "テイクが見つかりません。"))?;
    if take.status == "queued" {
        state.db().mark_take_canceled(&take_id)?;
    } else if take.status == "running" {
        state.queue().request_cancel(&take_id);
    }
    let updated = state
        .db()
        .take(&take_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "テイクが見つかりません。"))?;
    Ok(Json(updated))
}

pub async fn retake(
    State(state): State<AppState>,
    UrlPath(take_id): UrlPath<String>,
) -> ApiResult<(StatusCode, Json<TakeRecord>)> {
    let updated = state
        .db()
        .requeue_take(&take_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "テイクが見つかりません。"))?;
    state.queue().wake();
    Ok((StatusCode::ACCEPTED, Json(updated)))
}

#[derive(Deserialize)]
pub struct FavoriteTakeInput {
    favorite: bool,
}

pub async fn set_take_favorite(
    State(state): State<AppState>,
    UrlPath(take_id): UrlPath<String>,
    Json(input): Json<FavoriteTakeInput>,
) -> ApiResult<Json<TakeRecord>> {
    state
        .db()
        .set_take_favorite(&take_id, input.favorite)?
        .map(Json)
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "テイクが見つかりません。"))
}

pub async fn delete_take(
    State(state): State<AppState>,
    UrlPath(take_id): UrlPath<String>,
) -> ApiResult<StatusCode> {
    let maybe_path = state
        .db()
        .delete_take(&take_id)?
        .ok_or_else(|| AppError::new(StatusCode::NOT_FOUND, "テイクが見つかりません。"))?;
    if let Some(path) = maybe_path {
        crate::remove_recorded(&state, &path).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

// ---- Queue Hold (/api/hold) ----

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct WaitQuery {
    wait: Option<String>,
}

pub async fn get_hold(
    State(state): State<AppState>,
    Query(query): Query<WaitQuery>,
) -> ApiResult<Response> {
    let seconds = match query.wait.as_deref() {
        None | Some("") => 0,
        Some(raw) => raw
            .parse::<u64>()
            .map_err(|_| AppError::bad("wait は 0 以上の整数秒で指定してください。"))?,
    };
    let standing = queue::standing_after(&state, seconds).await?;
    Ok(Json(standing).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutHoldInput {
    by: String,
    reason: String,
    #[serde(default)]
    minutes: Option<u64>,
}

pub async fn put_hold(
    State(state): State<AppState>,
    Json(input): Json<PutHoldInput>,
) -> ApiResult<Json<queue::HoldStanding>> {
    let by = input.by.trim();
    if by.is_empty() {
        return Err(AppError::bad("by を指定してください。"));
    }
    if let Some(existing) = queue::active_hold(&state)?
        && existing.by != by
    {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            format!("すでに {} が一時停止中です。", existing.by),
        ));
    }
    let record = queue::new_hold_record(by, &input.reason, input.minutes);
    state.db().set_hold(&record)?;
    Ok(Json(queue::standing(&state)?))
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct DeleteHoldQuery {
    by: Option<String>,
}

pub async fn delete_hold(
    State(state): State<AppState>,
    Query(query): Query<DeleteHoldQuery>,
) -> ApiResult<Json<queue::HoldStanding>> {
    if let Some(existing) = queue::active_hold(&state)?
        && let Some(by) = query.by.as_deref().map(str::trim).filter(|s| !s.is_empty())
        && existing.by != by
    {
        return Err(AppError::new(
            StatusCode::CONFLICT,
            format!("一時停止の所有者は {} です。", existing.by),
        ));
    }
    state.db().clear_hold()?;
    state.queue().wake();
    Ok(Json(queue::standing(&state)?))
}
