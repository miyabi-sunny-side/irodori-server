//! Background async job queue worker and persistent hold controller.

use std::{
    collections::HashSet,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use serde::Serialize;
use tokio::sync::Notify;

use crate::{
    AppState,
    db::{HoldRecord, JobRecord, TakeRecord, now},
    generation::GenerateRequest,
};

/// Coordinates the background queue worker, cancellation, and persistent hold.
pub struct QueueControl {
    wake: Notify,
    idle_notify: Notify,
    busy: AtomicBool,
    canceled: Mutex<HashSet<String>>,
    /// Serializes direct synchronous requests (`POST /api/speech`) with background takes.
    gpu_gate: tokio::sync::Mutex<()>,
}

impl Default for QueueControl {
    fn default() -> Self {
        Self::new()
    }
}

impl QueueControl {
    pub fn new() -> Self {
        Self {
            wake: Notify::new(),
            idle_notify: Notify::new(),
            busy: AtomicBool::new(false),
            canceled: Mutex::new(HashSet::new()),
            gpu_gate: tokio::sync::Mutex::new(()),
        }
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn is_busy(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    pub fn request_cancel(&self, take_id: &str) {
        self.canceled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(take_id.to_owned());
        self.wake.notify_one();
    }

    fn is_canceled(&self, take_id: &str) -> bool {
        self.canceled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .contains(take_id)
    }

    fn clear_cancel(&self, take_id: &str) {
        self.canceled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(take_id);
    }

    pub async fn lock_gpu(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.gpu_gate.lock().await
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct HoldStanding {
    pub held: bool,
    pub hold: Option<HoldRecord>,
    pub idle: bool,
    pub queued: usize,
    pub running: usize,
}

/// Returns active hold (clearing it if its `until` timestamp has already passed).
pub fn active_hold(state: &AppState) -> rusqlite::Result<Option<HoldRecord>> {
    let db = state.db();
    let Some(hold) = db.get_hold()? else {
        return Ok(None);
    };
    if let Some(until) = &hold.until
        && let Ok(parsed) = DateTime::parse_from_rfc3339(until)
        && parsed.with_timezone(&Utc) <= Utc::now()
    {
        db.clear_hold()?;
        return Ok(None);
    }
    Ok(Some(hold))
}

pub fn standing(state: &AppState) -> rusqlite::Result<HoldStanding> {
    let hold = active_hold(state)?;
    let (queued, running) = state.db().queue_counts()?;
    let busy = state.queue().is_busy() || running > 0;
    Ok(HoldStanding {
        held: hold.is_some(),
        hold,
        idle: !busy,
        queued,
        running,
    })
}

/// Waits up to `wait_seconds` for the queue to become idle, then returns the current standing.
pub async fn standing_after(state: &AppState, wait_seconds: u64) -> rusqlite::Result<HoldStanding> {
    let deadline = Instant::now() + Duration::from_secs(wait_seconds.min(600));
    loop {
        let current = standing(state)?;
        if current.idle || wait_seconds == 0 || Instant::now() >= deadline {
            return Ok(current);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let _ = tokio::time::timeout(
            remaining.min(Duration::from_millis(250)),
            state.queue().idle_notify.notified(),
        )
        .await;
    }
}

pub fn build_request_for_take(job: &JobRecord, take: &TakeRecord) -> GenerateRequest {
    let mut req: GenerateRequest =
        serde_json::from_value(job.base_params.clone()).unwrap_or_default();
    if let Some(obj) = take.params.as_object()
        && let Ok(mut merged) = serde_json::to_value(&req)
        && let Some(dst) = merged.as_object_mut()
    {
        for (k, v) in obj {
            dst.insert(k.clone(), v.clone());
        }
        if let Ok(parsed) = serde_json::from_value::<GenerateRequest>(merged) {
            req = parsed;
        }
    }
    req.engine = Some(take.engine.clone());
    req.model.clone_from(&take.model);
    req.mode.clone_from(&job.mode);
    req.caption.clone_from(&job.caption);
    req.voice_id = job.voice_id;
    req.reference_ids.clone_from(&job.reference_ids);
    req.source_generation_id = job.source_generation_id;
    req.text.clone_from(&job.text);
    req.dictionary_enabled = job.dictionary_enabled;
    req.speed = job.speed;
    req.silence = job.silence;
    req.num_candidates = 1;
    if !take.preset_id.is_empty() {
        req.preset_id = Some(take.preset_id.clone());
    }
    if let Some(seed) = &take.seed {
        req.seed.clone_from(seed);
    }
    req
}

/// Spawns the background queue worker loop for `state`.
pub fn spawn_worker(state: AppState) {
    tokio::spawn(async move {
        let control = Arc::clone(state.queue());
        loop {
            // 1. Respect active hold (re-check periodically in case `until` expires).
            if let Ok(Some(hold)) = active_hold(&state) {
                let wait = hold
                    .until
                    .as_deref()
                    .and_then(|u| DateTime::parse_from_rfc3339(u).ok())
                    .map_or(Duration::from_secs(5), |dt| {
                        let secs = (dt.with_timezone(&Utc) - Utc::now()).num_seconds().max(1);
                        Duration::from_secs(u64::try_from(secs).unwrap_or(5).min(5))
                    });
                let _ = tokio::time::timeout(wait, control.wake.notified()).await;
                continue;
            }

            // 2. Pop next queued take.
            let polled = state.db().next_queued_take();
            let next = match polled {
                Ok(Some(take)) => take,
                Ok(None) => {
                    control.wake.notified().await;
                    continue;
                }
                Err(error) => {
                    tracing::error!(%error, "failed to poll queued take");
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };

            if control.is_canceled(&next.id) {
                let _ = state.db().mark_take_canceled(&next.id);
                control.clear_cancel(&next.id);
                continue;
            }

            let Ok(Some(job)) = state.db().job(&next.job_id) else {
                let _ = state
                    .db()
                    .mark_take_failed(&next.id, "親ジョブが見つかりません。");
                continue;
            };

            if !state.db().mark_take_running(&next.id).unwrap_or(false) {
                continue;
            }

            control.busy.store(true, Ordering::SeqCst);
            let gpu_guard = control.lock_gpu().await;
            let request = build_request_for_take(&job, &next);
            let label_id = job.label_id.clone();

            let take_id = next.id.clone();
            let cancel_check = async {
                loop {
                    if control.is_canceled(&take_id) {
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };

            let outcome = tokio::select! {
                res = crate::run_generation_in_label(state.clone(), request, label_id) => Some(res),
                () = cancel_check => None,
            };

            match outcome {
                None => {
                    let _ = state.db().mark_take_canceled(&next.id);
                    control.clear_cancel(&next.id);
                }
                Some(Ok((generations, _))) => {
                    if let Some(generated) = generations.into_iter().next() {
                        let _ = state.db().mark_take_done(
                            &next.id,
                            generated.id,
                            &generated.model,
                            generated.seed.as_deref(),
                        );
                    } else {
                        let _ = state
                            .db()
                            .mark_take_failed(&next.id, "音声が生成されませんでした。");
                    }
                }
                Some(Err(err)) => {
                    let _ = state.db().mark_take_failed(&next.id, &err.message);
                }
            }

            drop(gpu_guard);
            control.busy.store(false, Ordering::SeqCst);
            control.idle_notify.notify_waiters();
        }
    });
}

/// Computes an optional expiration timestamp from `minutes`.
pub fn compute_until(minutes: Option<u64>) -> Option<String> {
    minutes.filter(|m| *m > 0).map(|m| {
        let dt = Utc::now() + chrono::Duration::minutes(i64::try_from(m).unwrap_or(60));
        dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    })
}

pub fn new_hold_record(by: &str, reason: &str, minutes: Option<u64>) -> HoldRecord {
    HoldRecord {
        by: by.trim().to_owned(),
        reason: reason.trim().to_owned(),
        since: now(),
        until: compute_until(minutes),
    }
}
